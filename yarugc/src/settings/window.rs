// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use yarugc_ui_core::app::{RenderRootOptions, RenderRootSignal};
use yarugc_ui_core::core::{
    ErasedAction, Handled, TextEvent, WidgetId,
    keyboard::{Code, KeyState, KeyboardEvent},
};
use yarugc_views::core::{
    DynMessage, MessageCtx, MessageResult, ProxyError, RawProxy, SendMessage, View, ViewId,
    ViewPathTracker,
};
use yarugc_views::{InitialRootWidget, ViewCtx, WidgetRoot};
use yarugc_widgets::widgets::Passthrough;

use crate::CachedWindow;

use super::{Settings, SettingsEditor, SettingsTheme, settings_view};

type RootViewState = <WidgetRoot<SettingsEditor> as View<SettingsEditor, (), ViewCtx>>::ViewState;
type Actions = Rc<RefCell<VecDeque<(ErasedAction, WidgetId)>>>;

#[derive(Debug)]
struct SynchronousProxy;

impl RawProxy for SynchronousProxy {
    fn send_message(&self, _: Arc<[ViewId]>, message: SendMessage) -> Result<(), ProxyError> {
        // Settings controls are synchronous. No executor or separate event loop.
        Err(ProxyError::DriverFinished(message))
    }

    fn dyn_debug(&self) -> &dyn std::fmt::Debug {
        self
    }
}

/// A settings window using the host's existing retained UI, GPU and input router.
///
/// It owns no platform window, surface or event loop. Compose its cached surface
/// just like any other window. Call [`Self::sync_actions`] after forwarding input
/// and before refreshing, and [`Self::capture_text`] before ordinary key routing.
pub struct SettingsWindow {
    window: CachedWindow,
    editor: SettingsEditor,
    theme: SettingsTheme,
    actions: Actions,
    view: WidgetRoot<SettingsEditor>,
    view_state: RootViewState,
    context: ViewCtx,
}

impl std::fmt::Debug for SettingsWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsWindow")
            .field("window", &self.window)
            .field("editor", &self.editor)
            .field("theme", &self.theme)
            .finish_non_exhaustive()
    }
}

impl SettingsWindow {
    /// Build the native window with the same theme properties and fonts as its host.
    pub fn new(
        mut editor: SettingsEditor,
        theme: SettingsTheme,
        options: RenderRootOptions,
        mut signal_sink: impl FnMut(RenderRootSignal) + 'static,
    ) -> Self {
        let actions = Actions::default();
        let pending = Rc::clone(&actions);
        let mut context = ViewCtx::new(Arc::new(SynchronousProxy));
        let view = WidgetRoot::new(settings_view(&editor, theme));
        let (InitialRootWidget(widget), view_state) = view.build(&mut context, &mut editor);
        let mut window = CachedWindow::new(widget.new_widget, options, move |signal| {
            if let RenderRootSignal::Action(action, id) = signal {
                pending.borrow_mut().push_back((action, id));
            } else {
                signal_sink(signal);
            }
        });
        let root = window.root();
        if let Some(widget) = root
            .get_content_root()
            .and_then(|root| root.downcast::<Passthrough>())
        {
            let fallback = widget.inner().inner_id();
            root.set_focus_fallback(Some(fallback));
        }
        Self {
            window,
            editor,
            theme,
            actions,
            view,
            view_state,
            context,
        }
    }

    /// Access the underlying cached GPU window for input and composition.
    pub const fn window(&mut self) -> &mut CachedWindow {
        &mut self.window
    }

    /// Whether the retained widgets request a future animation frame.
    #[must_use = "Schedule the next host frame if needed."]
    pub fn needs_animation(&self) -> bool {
        self.window.needs_animation()
    }

    /// Read settings state without invalidating the window.
    pub const fn editor(&self) -> &SettingsEditor {
        &self.editor
    }

    /// Consume the user's request to close the modal.
    pub fn take_close_request(&mut self) -> bool {
        self.sync_actions();
        self.editor.take_close_request()
    }

    /// Change the host-owned theme without replacing the window or editor state.
    pub fn set_theme(&mut self, theme: SettingsTheme) {
        self.theme = theme;
        self.rebuild();
    }

    /// Drain pending native widget actions after dispatch, before layout or rendering.
    pub fn sync_actions(&mut self) {
        if !self.window.root().window_focused() && self.editor.capture.is_some() {
            self.editor.cancel_capture();
            self.editor.captured_release = None;
            self.rebuild();
        }
        loop {
            let Some((action, id)) = self.actions.borrow_mut().pop_front() else {
                break;
            };
            let Some(path) = self.context.get_id_path(id).cloned() else {
                continue;
            };
            let mut message = MessageCtx::new(
                std::mem::take(self.context.environment()),
                path,
                DynMessage(action),
            );
            let result = self.view.message(
                &mut self.view_state,
                &mut message,
                self.window.root(),
                &mut self.editor,
            );
            let (environment, _, _) = message.finish();
            *self.context.environment() = environment;
            if matches!(
                result,
                MessageResult::Action(()) | MessageResult::RequestRebuild
            ) {
                self.rebuild();
            }
        }
    }

    /// Give an event to the shortcut capture before normal keyboard routing.
    /// Only call for the focused settings window, and forward focus loss too.
    pub fn capture_text(&mut self, event: &TextEvent) -> Handled {
        self.sync_actions();
        let previous = self.editor.capture;
        let result = self.editor.capture_text(event);
        if result.is_handled() || self.editor.capture != previous {
            self.rebuild();
        }
        result
    }

    /// Handle a keyboard event addressed to the modal settings window.
    /// Capture takes precedence over Escape dismissal, including key releases.
    /// The host consumes the close request before routing another event.
    pub fn modal_keyboard(&mut self, event: KeyboardEvent) {
        let dismiss = event.code == Code::Escape
            && event.state == KeyState::Down
            && !event.repeat
            && !event.is_composing;
        let event = TextEvent::Keyboard(event);
        if self.capture_text(&event).is_handled() {
            return;
        }
        if dismiss {
            self.editor.request_close();
        } else {
            self.window.root().handle_text_event(&event);
            self.sync_actions();
        }
    }

    /// Apply a pending snapshot atomically at the host's frame boundary.
    /// The callback owns actual GPU reconfiguration, input mappings and persistence.
    /// On failure the host must leave the previous configuration active.
    pub fn apply_pending(&mut self, apply: impl FnOnce(&Settings) -> Result<(), String>) {
        self.sync_actions();
        let Some(settings) = self.editor.take_apply_request() else {
            return;
        };
        match apply(&settings) {
            Ok(()) => self.editor.applied_successfully(settings),
            Err(error) => self.editor.apply_failed(error),
        }
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let next = WidgetRoot::new(settings_view(&self.editor, self.theme));
        next.rebuild(
            &self.view,
            &mut self.view_state,
            &mut self.context,
            self.window.root(),
            &mut self.editor,
        );
        self.view = next;
    }
}
