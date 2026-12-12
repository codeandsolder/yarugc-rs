// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! A retained, scrollable set of text and typed action controls on a host surface.
use crate::{
    CachedWindow, Composition, Compositor, InputRouter, Layer, PlacedWindow, Placement, Refresh,
};
use yarugc_imaging::texture_render::{Backend, Renderer};
use yarugc_ui_core::kurbo::{Point, Rect};
use yarugc_ui_core::parley::FontContext;
use yarugc_ui_core::{
    app::{RenderDiagnostics, RenderRootOptions, RenderRootSignal, WindowSizePolicy},
    core::{ErasedAction, NewWidget, WidgetId},
    dpi::{PhysicalPosition, PhysicalSize},
    properties::{Background, Dimensions, Padding},
    ui_events::{
        ScrollDelta,
        pointer::{
            PointerButtons, PointerEvent, PointerId, PointerInfo, PointerScrollEvent, PointerState,
            PointerType, PointerUpdate,
        },
    },
};
use yarugc_widgets::{
    properties::{Gap, LineBreaking, types::CrossAxisAlignment},
    widgets::{Button, Flex, InvalidSliderState, Label, Portal, Slider, SliderMoved, SliderState},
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
        if let Ok(moved) = action.downcast::<SliderMoved>() {
            self.sliders.insert(id, moved.value);
        } else {
            self.buttons.push(id);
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

const MOUSE: PointerInfo = PointerInfo {
    pointer_id: Some(PointerId::PRIMARY),
    persistent_device_id: None,
    pointer_type: PointerType::Mouse,
};

/// Retained action UI. The host owns the GPU device and event loop.
pub struct ActionPanel<A> {
    window: CachedWindow,
    compositor: Compositor,
    rasterizer: Renderer,
    actions: Rc<RefCell<PendingActions>>,
    commands: HashMap<WidgetId, Command<A>>,
    pointer: PointerState,
    extent: [u32; 2],
    viewport: [u32; 2],
    scale: f64,
    captured: bool,
    fonts: FontContext,
    portal: WidgetId,
    pending_scroll: Option<Point>,
    composition: Option<Composition>,
    router: InputRouter,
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
            .content_must_fill(true),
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
            .field("extent", &self.extent)
            .field("viewport", &self.viewport)
            .field("commands", &self.commands.len())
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
        let actions = Rc::new(RefCell::new(PendingActions::default()));
        let fonts = FontContext::new();
        let (window, commands, portal) = build(model, extent, scale, &fonts, actions.clone());
        Ok(Self {
            window,
            commands,
            actions,
            fonts,
            compositor: Compositor::new(device, format),
            rasterizer: Renderer::new(backend)?,
            portal,
            pending_scroll: None,
            composition: None,
            router: InputRouter::default(),
            pointer: PointerState::default(),
            extent,
            viewport,
            scale,
            captured: false,
        })
    }

    /// Replace the action model while preserving the previous scroll position.
    pub fn sync(
        &mut self,
        model: PanelContent<A>,
        viewport: [u32; 2],
        extent: [u32; 2],
        scale: f64,
    ) {
        self.pending_scroll = self
            .window
            .root()
            .get_widget(self.portal)
            .and_then(|w| w.downcast::<Portal<Flex>>())
            .map(|w| w.get_viewport_pos());
        self.extent = extent;
        self.viewport = viewport;
        self.scale = scale;
        *self.actions.borrow_mut() = PendingActions::default();
        (self.window, self.commands, self.portal) =
            build(model, self.extent, scale, &self.fonts, self.actions.clone());
        self.captured = false;
        self.pointer.buttons = PointerButtons::default();
        self.composition = None;
        self.router = InputRouter::default();
        let position = self.pointer.position;
        self.cursor(position.x, position.y);
    }

    fn inside(&self) -> bool {
        let p = self.pointer.position;
        p.x >= 0.0
            && p.y >= 0.0
            && p.x < f64::from(self.extent[0])
            && p.y < f64::from(self.extent[1])
    }

    fn dispatch(&mut self, event: PointerEvent) {
        let placement = Placement::rect(Rect::new(
            0.0,
            0.0,
            f64::from(self.extent[0]),
            f64::from(self.extent[1]),
        ));
        self.router.pointer(
            &mut [PlacedWindow {
                root: self.window.root(),
                placement: &placement,
            }],
            event,
        );
    }

    /// Move the pointer in physical host coordinates, reporting panel ownership.
    pub fn cursor(&mut self, x: f64, y: f64) -> bool {
        self.pointer.position = PhysicalPosition::new(x, y);
        self.pointer.scale_factor = self.scale;
        self.dispatch(PointerEvent::Move(PointerUpdate {
            pointer: MOUSE,
            current: self.pointer.clone(),
            coalesced: vec![],
            predicted: vec![],
        }));
        self.inside() || self.captured
    }

    /// Deliver a primary button event and return any emitted actions.
    pub fn click(&mut self, pressed: bool) -> (bool, Vec<A>) {
        if (pressed && !self.inside()) || (!pressed && !self.captured) {
            return (false, Vec::new());
        }
        self.captured = pressed;
        let event = crate::input::primary_button(&mut self.pointer, MOUSE, pressed);
        self.dispatch(event);
        let actions = self.actions.borrow_mut().take(&mut self.commands, !pressed);
        (true, actions)
    }

    /// Deliver a scroll event when the pointer belongs to the panel.
    pub fn scroll(&mut self, delta: ScrollDelta) -> bool {
        if !self.inside() && !self.captured {
            return false;
        }
        self.dispatch(PointerEvent::Scroll(PointerScrollEvent {
            pointer: MOUSE,
            delta,
            state: self.pointer.clone(),
        }));
        true
    }

    /// Cancel held input when the host loses focus.
    pub fn cancel(&mut self) {
        self.captured = false;
        self.pointer.buttons = PointerButtons::default();
        self.pointer.pressure = 0.0;
        self.dispatch(PointerEvent::Cancel(MOUSE));
        self.actions
            .borrow_mut()
            .cancel(&mut self.window, &self.commands);
        self.window
            .root()
            .handle_text_event(&yarugc_ui_core::core::TextEvent::WindowFocusChange(false));
    }

    /// Reset scrolling on a navigation transition instead of restoring the old page.
    pub const fn reset_scroll(&mut self) {
        self.pending_scroll = Some(Point::ZERO);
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
        let refresh = self.window.refresh(
            &self.compositor,
            &mut self.rasterizer,
            adapter,
            device,
            queue,
        )?;
        if matches!(
            refresh,
            Refresh::Painted {
                reallocated: true,
                ..
            }
        ) {
            self.composition = None;
        }
        if let Some(position) = self.pending_scroll.take() {
            self.window.root().edit_widget(self.portal, |mut widget| {
                Portal::<Flex>::set_viewport_pos(&mut widget, position)
            });
            let restored = self.window.refresh(
                &self.compositor,
                &mut self.rasterizer,
                adapter,
                device,
                queue,
            )?;
            if matches!(
                restored,
                Refresh::Painted {
                    reallocated: true,
                    ..
                }
            ) {
                self.composition = None;
            }
        }
        if self.composition.is_none()
            && let Some(surface) = self.window.surface()
        {
            self.composition = Some(
                self.compositor
                    .prepare(self.viewport, &[Layer::at(surface, [0.0, 0.0])])?,
            );
        }
        if let Some(composition) = &self.composition {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.compositor.draw(&mut pass, composition)?;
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
    fn slider_drag_commits_once_and_cancel_restores_value() -> Result<()> {
        let actions = Rc::new(RefCell::new(PendingActions::default()));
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
        let (mut window, mut commands, _) = build(
            model,
            [360, 240],
            1.0,
            &test_font_context(),
            actions.clone(),
        );
        let id = *commands.keys().next().ok_or("slider")?;
        let _ = window.root().redraw_visual();
        let geometry = window.slot(id).ok_or("slider not visible")?;
        let point = |fraction| geometry.placement().transform() * Point::new(fraction, 0.5);
        let mut pointer = PointerState::default();
        let mut press = |window: &mut CachedWindow, fraction, down| {
            let at = point(fraction);
            pointer.position = PhysicalPosition::new(at.x, at.y);
            let event = crate::input::primary_button(&mut pointer, MOUSE, down);
            window.root().handle_pointer_event(&event);
        };
        // Pressing a track changes the real slider immediately, but the
        // host must not receive an edit until release.
        press(&mut window, 0.4, true);
        assert_eq!(
            actions.borrow_mut().take(&mut commands, false),
            [] as [f64; 0]
        );
        press(&mut window, 0.8, false);
        let committed = actions.borrow_mut().take(&mut commands, true);
        assert_eq!(committed.len(), 1);
        assert!((70.0..90.0).contains(&committed[0]));
        press(&mut window, 0.1, true);
        assert_eq!(
            actions.borrow_mut().take(&mut commands, false),
            [] as [f64; 0]
        );
        window
            .root()
            .handle_pointer_event(&PointerEvent::Cancel(MOUSE));
        actions.borrow_mut().cancel(&mut window, &commands);
        let slider = window
            .root()
            .get_widget(id)
            .and_then(|widget| widget.downcast::<Slider>())
            .ok_or("slider")?;
        assert_eq!(slider.value().to_bits(), committed[0].to_bits());
        assert_eq!(
            actions.borrow_mut().take(&mut commands, true),
            [] as [f64; 0]
        );
        Ok(())
    }
}
