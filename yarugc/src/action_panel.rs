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
    core::{NewWidget, WidgetId},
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
    properties::{Gap, types::CrossAxisAlignment},
    widgets::{Button, Flex, Label, Portal},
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
    actions: Rc<RefCell<Vec<WidgetId>>>,
    commands: HashMap<WidgetId, A>,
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

fn build_rows<A>(lines: Vec<PanelLine<A>>, commands: &mut HashMap<WidgetId, A>) -> Flex {
    let mut content = Flex::column().cross_axis_alignment(CrossAxisAlignment::Stretch);
    for line in lines {
        match line {
            PanelLine::Text(text) => {
                content = content.with_fixed(NewWidget::new(Label::new(text)));
            }
            PanelLine::Buttons(buttons) => {
                let mut row = Flex::row();
                for (title, action) in buttons {
                    let button = NewWidget::new(Button::with_text(title));
                    commands.insert(button.id(), action);
                    row = row.with(button, 1.0);
                }
                content = content.with_fixed(NewWidget::new(row));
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
    actions: Rc<RefCell<Vec<WidgetId>>>,
) -> (CachedWindow, HashMap<WidgetId, A>, WidgetId) {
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
            if let RenderRootSignal::Action(_, id) = signal {
                actions.borrow_mut().push(id);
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
        let actions = Rc::new(RefCell::new(Vec::new()));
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
        self.actions.borrow_mut().clear();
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
        let actions = std::mem::take(&mut *self.actions.borrow_mut())
            .into_iter()
            .filter_map(|id| self.commands.get(&id).cloned())
            .collect();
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
mod tests {
    use super::*;

    #[test]
    fn header_remains_visible_and_fixed_when_body_scrolls() -> Result<()> {
        let fonts = FontContext::new();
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
            Rc::new(RefCell::new(Vec::new())),
        );
        let id = |action| {
            commands
                .iter()
                .find_map(|(id, value)| (*value == action).then_some(*id))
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
}
