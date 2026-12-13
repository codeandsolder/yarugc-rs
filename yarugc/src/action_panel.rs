// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! A retained, scrollable set of text and typed action controls on a host surface.
use crate::{
    CachedWindow, CompositionCache, Compositor, InputRouter, Layer, PlacedWindow, Placement,
};
use yarugc_imaging::texture_render::{Backend, Renderer};
use yarugc_ui_core::kurbo::{Point, Rect};
use yarugc_ui_core::parley::FontContext;
use yarugc_ui_core::{
    app::{RenderDiagnostics, RenderRootOptions, RenderRootSignal, WindowSizePolicy},
    core::{
        ErasedAction, NewWidget, PointerButton, PointerEvent, PointerInfo, PointerType, TextEvent,
        WidgetId, pointer_event_state,
    },
    dpi::PhysicalSize,
    properties::{Background, Dimensions, Padding},
};
use yarugc_widgets::{
    properties::{Gap, LineBreaking, types::CrossAxisAlignment},
    widgets::{
        Button, ButtonPress, Flex, InvalidSliderState, Label, Portal, Slider, SliderMoved,
        SliderState,
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};

/// One row of content in a typed action panel.
#[derive(Debug)]
pub enum PanelLine<A> {
    /// Noninteractive text.
    Text(String),
    /// An equal-width row of buttons with application-owned actions.
    Buttons(Vec<(String, A)>),
    /// A native slider. The value is local to the panel during a drag;
    /// the host receives one command when the gesture is committed.
    Slider(PanelSlider<A>),
}

/// A validated slider and an application-owned command constructor.
pub struct PanelSlider<A> {
    state: SliderState,
    commit: Box<dyn Fn(f64) -> A>,
}

impl<A> std::fmt::Debug for PanelSlider<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PanelSlider")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<A> PanelSlider<A> {
    /// Create a slider with finite bounds, value and optional step.
    /// # Errors
    /// Invalid bounds, value or step.
    pub fn new(
        min: f64,
        max: f64,
        value: f64,
        step: Option<f64>,
        commit: impl Fn(f64) -> A + 'static,
    ) -> std::result::Result<Self, InvalidSliderState> {
        Ok(Self {
            state: SliderState::try_new(min, max, value, step)?,
            commit: Box::new(commit),
        })
    }
}

enum Command<A> {
    Button(A),
    Slider {
        committed: f64,
        commit: Box<dyn Fn(f64) -> A>,
    },
}

#[derive(Default)]
struct PendingActions {
    buttons: Vec<WidgetId>,
    sliders: HashMap<WidgetId, f64>,
}

impl PendingActions {
    fn record(&mut self, action: ErasedAction, id: WidgetId) {
        match action.downcast::<SliderMoved>() {
            Ok(moved) => {
                self.sliders.insert(id, moved.value);
            }
            Err(action) => {
                if let Ok(press) = action.downcast::<ButtonPress>()
                    && matches!(press.button, None | Some(PointerButton::Primary))
                {
                    self.buttons.push(id);
                }
            }
        }
    }

    fn take<A: Clone>(
        &mut self,
        commands: &mut HashMap<WidgetId, Command<A>>,
        commit_sliders: bool,
    ) -> Vec<A> {
        let mut actions = self
            .buttons
            .drain(..)
            .filter_map(|id| {
                if let Some(Command::Button(action)) = commands.get(&id) {
                    Some(action.clone())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if commit_sliders {
            for (id, value) in self.sliders.drain() {
                if let Some(Command::Slider { committed, commit }) = commands.get_mut(&id)
                    && committed.to_bits() != value.to_bits()
                {
                    actions.push(commit(value));
                    *committed = value;
                }
            }
        }
        actions
    }

    fn cancel<A>(&mut self, window: &mut CachedWindow, commands: &HashMap<WidgetId, Command<A>>) {
        self.buttons.clear();
        for (id, _) in self.sliders.drain() {
            if let Some(Command::Slider { committed, .. }) = commands.get(&id) {
                window
                    .root()
                    .edit_widget(id, |mut widget| Slider::set_value(&mut widget, *committed));
            }
        }
    }
}

/// Model of a retained action panel. Header rows remain visible while the
/// body scrolls, so navigation and primary actions are always reachable.
#[derive(Debug)]
pub struct PanelContent<A> {
    /// Pinned controls above the scroll viewport.
    pub header: Vec<PanelLine<A>>,
    /// Independently scrolling content.
    pub body: Vec<PanelLine<A>>,
}

/// Retained action UI. The host owns the GPU device and event loop.
pub struct ActionPanel<A> {
    controls: PanelControls<A>,
    compositor: Compositor,
    rasterizer: Renderer,
    viewport: [u32; 2],
    fonts: FontContext,
    composition: CompositionCache,
}

struct PanelControls<A> {
    window: CachedWindow,
    actions: Rc<RefCell<PendingActions>>,
    commands: HashMap<WidgetId, Command<A>>,
    portal: WidgetId,
    router: InputRouter,
    extent: [u32; 2],
}

impl<A: Clone> PanelControls<A> {
    fn new(
        model: PanelContent<A>,
        extent: [u32; 2],
        scale: f64,
        fonts: &FontContext,
        position: Point,
    ) -> Self {
        let actions = Rc::new(RefCell::new(PendingActions::default()));
        let (window, commands, portal) =
            build(model, extent, scale, fonts, actions.clone(), position);
        Self {
            window,
            actions,
            commands,
            portal,
            router: InputRouter::default(),
            extent,
        }
    }

    fn placement(&self) -> Placement {
        Placement::rect(Rect::new(
            0.0,
            0.0,
            f64::from(self.extent[0]),
            f64::from(self.extent[1]),
        ))
    }

    fn pointer_event(&mut self, event: PointerEvent) -> (bool, Vec<A>) {
        let (pointer, state) = pointer_event_state(&event);
        let inside = state.is_some_and(|state| {
            (0.0..f64::from(self.extent[0])).contains(&state.position.x)
                && (0.0..f64::from(self.extent[1])).contains(&state.position.y)
        });
        let root = self.window.root();
        let captured = root.captures_pointer(&pointer);
        let initial_capture = root.pointer_capture_target().is_some();
        let visible = root.has_pointer_position_for(pointer);
        let release = matches!(&event, PointerEvent::Up(_));
        let cancel = matches!(&event, PointerEvent::Cancel(_));
        let placement = self.placement();
        let handled = self
            .router
            .pointer(
                &mut [PlacedWindow {
                    root: self.window.root(),
                    placement: &placement,
                }],
                event,
            )
            .is_handled();
        let remaining_capture = self.window.root().pointer_capture_target().is_some();
        let mut pending = self.actions.borrow_mut();
        if (initial_capture && !remaining_capture && !(captured && release))
            || (cancel && !remaining_capture)
        {
            pending.cancel(&mut self.window, &self.commands);
        }
        let actions = pending.take(&mut self.commands, !remaining_capture);
        drop(pending);
        (
            inside || captured || handled || (cancel && visible),
            actions,
        )
    }

    fn text_event(&mut self, event: &TextEvent) -> (bool, Vec<A>) {
        if matches!(event, TextEvent::WindowFocusChange(false)) {
            self.cancel();
            return (true, Vec::new());
        }
        let placement = self.placement();
        let initial_capture = self.window.root().pointer_capture_target().is_some();
        let handled = self
            .router
            .text(
                &mut [PlacedWindow {
                    root: self.window.root(),
                    placement: &placement,
                }],
                event,
            )
            .is_handled();
        let remaining_capture = self.window.root().pointer_capture_target().is_some();
        let mut pending = self.actions.borrow_mut();
        if initial_capture && !remaining_capture {
            pending.cancel(&mut self.window, &self.commands);
        }
        let actions = pending.take(&mut self.commands, !remaining_capture);
        (handled, actions)
    }

    fn cancel(&mut self) {
        let _ = self.pointer_event(PointerEvent::Cancel(PointerInfo {
            pointer_id: None,
            persistent_device_id: None,
            pointer_type: PointerType::Unknown,
        }));
        let placement = self.placement();
        self.router.focus(
            &mut [PlacedWindow {
                root: self.window.root(),
                placement: &placement,
            }],
            None,
        );
    }
}

fn wrapped_label(text: String) -> NewWidget<Label> {
    NewWidget::new(Label::new(text)).with_props(LineBreaking::WordWrap)
}

fn build_rows<A>(lines: Vec<PanelLine<A>>, commands: &mut HashMap<WidgetId, Command<A>>) -> Flex {
    let mut content = Flex::column().cross_axis_alignment(CrossAxisAlignment::Stretch);
    for line in lines {
        match line {
            PanelLine::Text(text) => {
                content = content.with_fixed(wrapped_label(text));
            }
            PanelLine::Buttons(buttons) => {
                let mut row = Flex::row();
                for (title, action) in buttons {
                    let button = NewWidget::new(Button::new(wrapped_label(title)));
                    commands.insert(button.id(), Command::Button(action));
                    row = row.with(button, 1.0);
                }
                content = content.with_fixed(NewWidget::new(row));
            }
            PanelLine::Slider(slider) => {
                let widget = NewWidget::new(Slider::from_state(slider.state));
                commands.insert(
                    widget.id(),
                    Command::Slider {
                        committed: slider.state.value(),
                        commit: slider.commit,
                    },
                );
                content = content.with_fixed(widget);
            }
        }
    }
    content
}

fn build<A>(
    model: PanelContent<A>,
    extent: [u32; 2],
    scale: f64,
    fonts: &FontContext,
    actions: Rc<RefCell<PendingActions>>,
    position: Point,
) -> (CachedWindow, HashMap<WidgetId, Command<A>>, WidgetId) {
    let mut commands = HashMap::new();
    let header = (!model.header.is_empty()).then(|| build_rows(model.header, &mut commands));
    let content = build_rows(model.body, &mut commands);
    let px = yarugc_ui_core::layout::Length::px;
    let mut defaults = yarugc_widgets::theme::default_property_set();
    defaults.insert::<Flex, _>(Gap::new(px(4.0)));
    defaults.insert::<Button, _>(Padding::from_vh(px(3.0), px(6.0)));
    let portal = NewWidget::new(
        Portal::new(NewWidget::new(content).with_props(Padding::all(px(8.0))))
            .constrain_horizontal(true)
            .content_must_fill(true)
            .with_viewport_pos(position),
    )
    .with_props(Dimensions::STRETCH);
    let id = portal.id();
    let mut layout = Flex::column().cross_axis_alignment(CrossAxisAlignment::Stretch);
    if let Some(header) = header {
        layout = layout.with_fixed(NewWidget::new(header).with_props(Padding::all(px(8.0))));
    }
    let root = NewWidget::new(layout.with(portal, 1.0))
        .with_props(Dimensions::STRETCH)
        .with_props(Background::Color(peniko::Color::from_rgb8(24, 28, 35)));
    let window = CachedWindow::new(
        root,
        RenderRootOptions {
            default_properties: Arc::new(defaults),
            font_context: fonts.clone(),
            diagnostics: RenderDiagnostics::default(),
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(extent[0], extent[1]),
            scale_factor: scale,
        },
        move |signal| {
            if let RenderRootSignal::Action(action, id) = signal {
                actions.borrow_mut().record(action, id);
            }
        },
    );
    (window, commands, id)
}

impl<A> std::fmt::Debug for ActionPanel<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionPanel")
            .field("extent", &self.controls.extent)
            .field("viewport", &self.viewport)
            .field("commands", &self.controls.commands.len())
            .finish_non_exhaustive()
    }
}

impl<A: Clone> ActionPanel<A> {
    /// Construct controls on an existing device.
    ///
    /// # Errors
    /// Returns an error when the requested imaging backend is unavailable.
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        model: PanelContent<A>,
        viewport: [u32; 2],
        extent: [u32; 2],
        scale: f64,
        backend: Backend,
    ) -> Result<Self> {
        let fonts = FontContext::new();
        Ok(Self {
            controls: PanelControls::new(model, extent, scale, &fonts, Point::ORIGIN),
            fonts,
            compositor: Compositor::new(device, format),
            rasterizer: Renderer::new(backend)?,
            composition: CompositionCache::default(),
            viewport,
        })
    }

    /// Replace the action model while preserving the previous scroll position.
    /// The new tree starts without a captured pointer or focused widget.
    pub fn sync(
        &mut self,
        model: PanelContent<A>,
        viewport: [u32; 2],
        extent: [u32; 2],
        scale: f64,
    ) {
        let position = self
            .controls
            .window
            .root()
            .get_widget(self.controls.portal)
            .and_then(|w| w.downcast::<Portal<Flex>>())
            .map_or(Point::ORIGIN, |w| w.get_viewport_pos());
        self.controls = PanelControls::new(model, extent, scale, &self.fonts, position);
        self.viewport = viewport;
    }

    /// Deliver a translated pointer event in physical host coordinates.
    /// Returns whether the panel owns the event and the completed actions.
    /// The root's actual contact capture, not a second synthetic mouse state,
    /// retains an interaction outside the panel. Sliders commit on release.
    pub fn pointer_event(&mut self, event: PointerEvent) -> (bool, Vec<A>) {
        self.controls.pointer_event(event)
    }

    /// Deliver shared keyboard, clipboard, IME or focus events to the panel.
    /// Uncaptured keyboard slider edits commit immediately.
    pub fn text_event(&mut self, event: &TextEvent) -> (bool, Vec<A>) {
        self.controls.text_event(event)
    }

    /// Cancel held input and restore uncommitted slider edits on host blur.
    pub fn cancel(&mut self) {
        self.controls.cancel();
    }

    /// Reset scrolling on a navigation transition instead of restoring the old page.
    pub fn reset_scroll(&mut self) {
        self.controls
            .window
            .root()
            .edit_widget(self.controls.portal, |mut widget| {
                Portal::<Flex>::set_viewport_pos(&mut widget, Point::ORIGIN)
            });
    }

    /// Whether the panel needs another host frame for its retained animations.
    #[must_use = "Schedule another frame while panel widgets are animating."]
    pub fn needs_animation(&self) -> bool {
        self.controls.window.needs_animation()
    }

    /// Composite at native resolution after the host scene.
    ///
    /// # Errors
    /// Returns an error if retained rendering or composition fails.
    pub fn draw(
        &mut self,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
    ) -> Result<()> {
        self.controls
            .window
            .root()
            .advance_animation(yarugc_ui_core::util::Instant::now());
        let _ = self.controls.window.refresh(
            &self.compositor,
            &mut self.rasterizer,
            adapter,
            device,
            queue,
        )?;
        let layer = self
            .controls
            .window
            .surface()
            .map(|surface| Layer::at(surface, [0.0, 0.0]));
        if let Some(composition) =
            self.composition
                .prepare(&self.compositor, self.viewport, layer.as_slice())?
        {
            self.compositor
                .encode_overlay(encoder, target, composition, None)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../yarugc_ui_testing/resources/fonts/context.rs"]
mod font_fixture;

#[cfg(test)]
mod tests {
    use super::font_fixture::test_font_context;
    use super::*;

    #[test]
    fn header_remains_visible_and_fixed_when_body_scrolls() -> Result<()> {
        let fonts = test_font_context();
        let model = PanelContent {
            header: vec![PanelLine::Buttons(vec![("Header".into(), 0)])],
            body: (1..=30)
                .map(|id| PanelLine::Buttons(vec![(format!("Item {id}"), id)]))
                .collect(),
        };
        let (mut window, commands, portal) = build(
            model,
            [360, 240],
            1.0,
            &fonts,
            Rc::new(RefCell::new(PendingActions::default())),
            Point::ORIGIN,
        );
        let id = |action| {
            commands.iter().find_map(|(id, command)| {
                matches!(command, Command::Button(value) if *value == action).then_some(*id)
            })
        };
        let header = id(0).ok_or("header action")?;
        let first = id(1).ok_or("first action")?;
        let last = id(30).ok_or("last action")?;
        let _ = window.root().redraw_visual();
        let header_before = window.slot(header).ok_or("header not visible")?;
        assert!(window.slot(first).is_some());
        assert!(window.slot(last).is_none());
        window.root().edit_widget(portal, |mut widget| {
            Portal::<Flex>::set_viewport_pos(&mut widget, Point::new(0.0, 10000.0))
        });
        let _ = window.root().redraw_visual();
        assert_eq!(window.slot(header), Some(header_before));
        assert!(window.slot(first).is_none());
        assert!(window.slot(last).is_some());
        Ok(())
    }

    #[test]
    fn restored_scroll_is_clamped_and_applied_before_first_paint() -> Result<()> {
        let model = |count| PanelContent {
            header: vec![PanelLine::Buttons(vec![("Header".into(), 0)])],
            body: (1..=count)
                .map(|id| PanelLine::Buttons(vec![(format!("Item {id}"), id)]))
                .collect(),
        };
        let fonts = test_font_context();
        let create = |count, position| {
            build(
                model(count),
                [360, 240],
                1.0,
                &fonts,
                Rc::new(RefCell::new(PendingActions::default())),
                position,
            )
        };
        let (mut window, commands, portal) = create(30, Point::new(500.0, 10000.0));
        let button = |action| {
            commands.iter().find_map(|(id, command)| {
                matches!(command, Command::Button(value) if *value == action).then_some(*id)
            })
        };
        let position = window
            .root()
            .get_widget(portal)
            .and_then(|w| w.downcast::<Portal<Flex>>())
            .ok_or("portal")?
            .get_viewport_pos();
        assert!(
            position.y > 0.0 && position.y < 10000.0,
            "initial offset is clamped by first layout"
        );
        assert_eq!(
            position.x, 0.0,
            "constrained horizontal axis does not scroll"
        );
        assert!(
            window.slot(button(0).ok_or("header")?).is_some(),
            "header is visible without painting"
        );
        assert!(
            window.slot(button(1).ok_or("first item")?).is_none(),
            "first row is already scrolled away"
        );
        assert!(
            window.slot(button(30).ok_or("last item")?).is_some(),
            "last row is visible before first paint"
        );
        let (mut shorter, _, portal) = create(1, position);
        let actual = shorter
            .root()
            .get_widget(portal)
            .and_then(|w| w.downcast::<Portal<Flex>>())
            .ok_or("shorter portal")?
            .get_viewport_pos();
        assert_eq!(
            actual,
            Point::ORIGIN,
            "restoring into a shorter page clamps to its new bounds"
        );
        Ok(())
    }

    #[test]
    fn long_text_and_button_labels_wrap_inside_narrow_panel() -> Result<()> {
        let marker_position = |paragraph: String, title: String| -> Result<f64> {
            let model = PanelContent {
                header: Vec::new(),
                body: vec![
                    PanelLine::Text(paragraph),
                    PanelLine::Buttons(vec![(title, 0), ("Other".into(), 1)]),
                    PanelLine::Buttons(vec![("Marker".into(), 2)]),
                ],
            };
            let (mut window, commands, _) = build(
                model,
                [260, 400],
                1.0,
                &test_font_context(),
                Rc::new(RefCell::new(PendingActions::default())),
                Point::ORIGIN,
            );
            let marker = commands
                .iter()
                .find_map(|(id, command)| matches!(command, Command::Button(2)).then_some(*id))
                .ok_or("missing marker")?;
            let _ = window.root().redraw_visual();
            let geometry = window.slot(marker).ok_or("marker is not visible")?;
            Ok((geometry.placement().transform() * Point::new(0.5, 0.5)).y)
        };
        let short = marker_position("One line".into(), "Short".into())?;
        let paragraph = marker_position(
            "A long description of a configurable part with several words that need multiple lines at a narrow viewport width.".into(),
            "Short".into(),
        )?;
        let button = marker_position("One line".into(), "A particularly long part name".into())?;
        assert!(
            paragraph > short + 20.0,
            "wrapped text: {paragraph}, baseline: {short}"
        );
        assert!(
            button > short + 5.0,
            "wrapped button: {button}, baseline: {short}"
        );
        Ok(())
    }

    #[test]
    fn typed_slider_drag_commits_once_and_cancel_restores_value() -> Result<()> {
        use yarugc_ui_core::core::{PointerButtonEvent, PointerId, PointerState, PointerUpdate};
        use yarugc_ui_core::dpi::PhysicalPosition;
        let model = PanelContent {
            header: Vec::new(),
            body: vec![PanelLine::Slider(PanelSlider::new(
                0.0,
                100.0,
                20.0,
                Some(1.0),
                |value| value,
            )?)],
        };
        let mut controls =
            PanelControls::new(model, [360, 240], 1.0, &test_font_context(), Point::ORIGIN);
        let id = *controls.commands.keys().next().ok_or("slider")?;
        let _ = controls.window.root().redraw_visual();
        let geometry = controls.window.slot(id).ok_or("slider not visible")?;
        let point = |fraction| geometry.placement().transform() * Point::new(fraction, 0.5);
        let pointer = |id| PointerInfo {
            pointer_id: PointerId::new(id),
            persistent_device_id: None,
            pointer_type: PointerType::Touch,
        };
        let state = |fraction| {
            let at = point(fraction);
            PointerState {
                position: PhysicalPosition::new(at.x, at.y),
                ..Default::default()
            }
        };
        let edge = |id, fraction, down, button| {
            let mut state = state(fraction);
            if down {
                state.buttons.insert(button);
            }
            let edge = PointerButtonEvent {
                pointer: pointer(id),
                button: Some(button),
                state,
            };
            if down {
                PointerEvent::Down(edge)
            } else {
                PointerEvent::Up(edge)
            }
        };
        let primary = PointerButton::Primary;
        let (consumed, actions) = controls.pointer_event(edge(2, 0.4, true, primary));
        assert!(consumed);
        assert!(actions.is_empty(), "press does not commit the edit");
        assert!(
            controls
                .pointer_event(edge(3, 0.1, false, primary))
                .1
                .is_empty(),
            "other contact cannot commit"
        );
        assert!(
            controls
                .pointer_event(edge(2, 0.1, false, PointerButton::Secondary))
                .1
                .is_empty(),
            "wrong button cannot commit"
        );
        let (_, actions) = controls.pointer_event(PointerEvent::Move(PointerUpdate {
            pointer: pointer(2),
            current: state(0.6),
            coalesced: vec![],
            predicted: vec![],
        }));
        assert!(actions.is_empty(), "motion does not commit the edit");
        let (consumed, committed) = controls.pointer_event(edge(2, 0.8, false, primary));
        assert!(consumed);
        assert_eq!(committed.len(), 1);
        assert!((70.0..90.0).contains(&committed[0]));
        let _ = controls.pointer_event(edge(4, 0.1, true, primary));
        assert_eq!(
            controls.pointer_event(PointerEvent::Cancel(pointer(5))).1,
            [] as [f64; 0]
        );
        assert!(controls.window.root().captures_pointer(&pointer(4)));
        controls.cancel();
        let slider = controls
            .window
            .root()
            .get_widget(id)
            .and_then(|widget| widget.downcast::<Slider>())
            .ok_or("slider")?;
        assert_eq!(slider.value().to_bits(), committed[0].to_bits());
        assert!(
            controls
                .pointer_event(edge(4, 0.2, false, primary))
                .1
                .is_empty(),
            "late release after cancel does not commit"
        );
        Ok(())
    }

    #[test]
    fn action_panel_uses_known_primary_and_focused_keyboard_activation() -> Result<()> {
        use yarugc_ui_core::core::{PointerButtonEvent, PointerId, PointerState, keyboard::Key};
        use yarugc_ui_core::dpi::PhysicalPosition;
        let model = PanelContent {
            header: vec![PanelLine::Buttons(vec![("Action".to_owned(), 7)])],
            body: Vec::new(),
        };
        let mut controls =
            PanelControls::new(model, [360, 240], 1.0, &test_font_context(), Point::ORIGIN);
        let id = *controls.commands.keys().next().ok_or("button")?;
        let _ = controls.window.root().redraw_visual();
        let geometry = controls.window.slot(id).ok_or("button not visible")?;
        let point = geometry.placement().transform() * Point::new(0.5, 0.5);
        let pointer = PointerInfo {
            pointer_id: Some(PointerId::PRIMARY),
            persistent_device_id: None,
            pointer_type: PointerType::Mouse,
        };
        for button in [
            None,
            Some(PointerButton::Secondary),
            Some(PointerButton::Primary),
        ] {
            let edge = PointerButtonEvent {
                pointer,
                button,
                state: PointerState {
                    position: PhysicalPosition::new(point.x, point.y),
                    ..Default::default()
                },
            };
            assert_eq!(
                controls.pointer_event(PointerEvent::Down(edge.clone())).1,
                [] as [i32; 0]
            );
            let actions = controls.pointer_event(PointerEvent::Up(edge)).1;
            if button == Some(PointerButton::Primary) {
                assert_eq!(actions, [7]);
            } else {
                assert_eq!(actions, [] as [i32; 0]);
            }
        }
        assert_eq!(
            controls
                .text_event(&TextEvent::key_down(Key::Character(" ".into())))
                .1,
            [] as [i32; 0]
        );
        assert_eq!(
            controls
                .text_event(&TextEvent::key_up(Key::Character(" ".into())))
                .1,
            [7]
        );
        controls.cancel();
        assert_eq!(
            controls
                .text_event(&TextEvent::key_up(Key::Character(" ".into())))
                .1,
            [] as [i32; 0]
        );
        Ok(())
    }
}
