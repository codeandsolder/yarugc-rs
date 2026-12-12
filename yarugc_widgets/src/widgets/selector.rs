// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use accesskit::{Node, Role};
use tracing::{Span, trace_span};

use super::selection_control::Activation;
use crate::core::keyboard::{Key, NamedKey};
use crate::core::{
    AccessCtx, AccessEvent, ComposeCtx, EventCtx, LayerPlacement, PointerButton,
    PointerButtonEvent, PointerEvent, PropertiesMut, PropertiesRef, TextEvent, Update, UpdateCtx,
    Widget, WidgetId, WidgetMut, WidgetPod,
};
use crate::kurbo::Rect;
use crate::layers::SelectorMenu;
use crate::layout::{AsUnit, UnitPoint};
use crate::theme;
use crate::widgets::Label;

/// A selector which displays a list of options when you click it.
///
/// This is called a "combo box" in some frameworks.
pub struct Selector {
    options: Vec<String>,
    selected_option: Option<usize>,
    child: WidgetPod<Label>,
    activation: Activation,
    popup_anchor: Option<Rect>,
    active_option: Option<(WidgetId, WidgetId)>,
}

impl std::fmt::Debug for Selector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Selector")
            .field("option_count", &self.options.len())
            .field("selected_option", &self.selected_option)
            .field("child", &self.child)
            .field("activation", &self.activation)
            .field("popup_anchor", &self.popup_anchor)
            .field("active_option", &self.active_option)
            .finish_non_exhaustive()
    }
}

/// The requested option index does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidSelection {
    /// Requested index.
    pub index: usize,
    /// Number of available options.
    pub len: usize,
}

impl std::fmt::Display for InvalidSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "selector index {} outside {} options",
            self.index, self.len
        )
    }
}

impl std::error::Error for InvalidSelection {}

// --- MARK: BUILDERS
impl Selector {
    /// Creates a selector. An empty list has no selected option and cannot open a menu.
    #[must_use = "Use the configured selector."]
    pub fn new(options: Vec<String>) -> Self {
        let selected_option = (!options.is_empty()).then_some(0);
        let text = options.first().cloned().unwrap_or_default();
        Self {
            options,
            selected_option,
            child: WidgetPod::new(Label::new(text)),
            activation: Activation::new(),
            popup_anchor: None,
            active_option: None,
        }
    }

    /// Builder method to pre-set the widget's initial option.
    ///
    /// # Errors
    ///
    /// Returns an error if the index is outside the list.
    pub fn with_selected_option(
        mut self,
        selected_option: usize,
    ) -> Result<Self, InvalidSelection> {
        self.option(selected_option)?;
        self.selected_option = Some(selected_option);
        Ok(self)
    }

    /// The selected option index, or None for an empty list.
    #[must_use = "Inspect the selected option."]
    pub const fn selected_option(&self) -> Option<usize> {
        self.selected_option
    }

    fn option(&self, index: usize) -> Result<&str, InvalidSelection> {
        self.options
            .get(index)
            .map(String::as_str)
            .ok_or(InvalidSelection {
                index,
                len: self.options.len(),
            })
    }

    fn update_label(this: &mut WidgetMut<'_, Self>) {
        let text = this
            .widget
            .selected_option
            .and_then(|idx| this.widget.options.get(idx))
            .cloned()
            .unwrap_or_default();
        if let Some(mut child) = Self::child_mut(this) {
            Label::set_text(&mut child, text);
        }
        this.ctx.request_accessibility_update();
    }
}

// --- MARK: WIDGETMUT
impl Selector {
    /// Replaces the list of options, selecting the first if present.
    pub fn set_options(this: &mut WidgetMut<'_, Self>, options: Vec<String>) {
        if let Some(id) = this.ctx.get_attached_layer::<SelectorMenu>() {
            this.ctx.remove_layer(id);
        }
        this.widget.selected_option = (!options.is_empty()).then_some(0);
        this.widget.options = options;
        Self::update_label(this);
    }

    /// Selects the given option, closing any open menu.
    ///
    /// # Errors
    ///
    /// Returns an error without changing the selection if the index is outside the list.
    pub fn select_option(
        this: &mut WidgetMut<'_, Self>,
        selected_option: usize,
    ) -> Result<(), InvalidSelection> {
        this.widget.option(selected_option)?;
        if let Some(id) = this.ctx.get_attached_layer::<SelectorMenu>() {
            this.ctx.remove_layer(id);
        }
        this.widget.selected_option = Some(selected_option);
        Self::update_label(this);
        Ok(())
    }

    pub(crate) fn set_active_option(
        this: &mut WidgetMut<'_, Self>,
        menu: WidgetId,
        option: Option<WidgetId>,
    ) {
        if this.ctx.get_attached_layer::<SelectorMenu>() == Some(menu) {
            this.widget.active_option = option.map(|option| (menu, option));
            this.ctx.request_accessibility_update();
        }
    }

    pub(crate) fn pick_from_menu(this: &mut WidgetMut<'_, Self>, menu: WidgetId, index: usize) {
        if this.ctx.get_attached_layer::<SelectorMenu>() != Some(menu)
            || this.ctx.is_disabled()
            || this.ctx.is_stashed()
        {
            return;
        }
        let Ok(selected_content) = this.widget.option(index).map(str::to_owned) else {
            return;
        };
        if Self::select_option(this, index).is_ok() {
            this.ctx
                .submit_action::<SelectionChanged>(SelectionChanged {
                    selected_content,
                    index,
                });
        }
    }

    /// Returns a mutable reference to the child label.
    pub fn child_mut<'t>(this: &'t mut WidgetMut<'_, Self>) -> Option<WidgetMut<'t, Label>> {
        this.ctx.get_mut(this.widget.child.id())
    }
}

/// A [`Selector`]'s option was picked.
#[derive(PartialEq, Eq, Debug)]
pub struct SelectionChanged {
    /// The content of the picked selection.
    pub selected_content: String,
    /// The index of the picked selection.
    pub index: usize,
}

// --- MARK: HELPERS

impl Selector {
    fn activate_keyboard(&mut self, ctx: &mut EventCtx<'_>) {
        if let Some(menu) = ctx.get_attached_layer::<SelectorMenu>() {
            ctx.mutate_later::<SelectorMenu>(menu, |mut menu| {
                SelectorMenu::commit_highlight(&mut menu);
            });
        } else {
            self.toggle_selector_layer(ctx);
        }
    }

    fn toggle_selector_layer(&mut self, ctx: &mut EventCtx<'_>) {
        if let Some(id) = ctx.get_attached_layer::<SelectorMenu>() {
            ctx.remove_layer(id);
            return;
        }
        let Some(selected_option) = self.selected_option else {
            return;
        };
        let menu = SelectorMenu::new(ctx.widget_id(), &self.options, selected_option);
        let active = menu.active_option_id();
        let menu = menu.prepare();
        self.active_option = active.map(|option| (menu.id(), option));
        let anchor = ctx.window_transform().transform_rect_bbox(ctx.border_box());
        self.popup_anchor = Some(anchor);
        ctx.create_attached_layer(menu, LayerPlacement::Popup(anchor));
    }
}

// --- MARK: IMPL WIDGET
impl Widget for Selector {
    type Action = SelectionChanged;

    // The standard control minimum keeps adjacent widgets aligned.
    yarugc_ui_core::single_child_container!(
        child,
        UnitPoint::CENTER,
        min = (
            theme::SELECTOR_MIN_WIDTH.px(),
            theme::BORDERED_WIDGET_HEIGHT.px()
        )
    );

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        // A click on an already open selector closes it on press. Do not
        // capture that press or its release would reopen the menu.
        if matches!(
            event,
            PointerEvent::Down(PointerButtonEvent {
                button: Some(PointerButton::Primary),
                ..
            })
        ) && let Some(id) = ctx.get_attached_layer::<SelectorMenu>()
        {
            ctx.remove_layer(id);
            ctx.set_handled();
        } else if self.selected_option.is_some() && Activation::pointer(ctx, event) {
            self.toggle_selector_layer(ctx);
        }
    }

    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        if matches!(event, TextEvent::WindowFocusChange(false))
            && let Some(id) = ctx.get_attached_layer::<SelectorMenu>()
        {
            ctx.remove_layer(id);
        }
        if let TextEvent::Keyboard(event) = event
            && ctx.is_focus_target()
            && event.state.is_down()
        {
            match event.key {
                Key::Named(NamedKey::Enter) if !event.repeat && self.selected_option.is_some() => {
                    self.activate_keyboard(ctx);
                    ctx.set_handled();
                }
                Key::Named(
                    key @ (NamedKey::ArrowUp
                    | NamedKey::ArrowDown
                    | NamedKey::Home
                    | NamedKey::End
                    | NamedKey::PageUp
                    | NamedKey::PageDown),
                ) if self.selected_option.is_some() => {
                    if let Some(menu) = ctx.get_attached_layer::<SelectorMenu>() {
                        ctx.mutate_later::<SelectorMenu>(menu, move |mut menu| {
                            SelectorMenu::navigate(&mut menu, key);
                        });
                    } else if matches!(key, NamedKey::ArrowUp | NamedKey::ArrowDown) {
                        self.toggle_selector_layer(ctx);
                    } else {
                        return;
                    }
                    ctx.set_handled();
                }
                Key::Named(NamedKey::Escape) => {
                    if let Some(id) = ctx.get_attached_layer::<SelectorMenu>() {
                        ctx.remove_layer(id);
                        ctx.set_handled();
                    }
                }
                _ => {}
            }
        }
        if self.activation.keyboard(ctx, event) && self.selected_option.is_some() {
            self.activate_keyboard(ctx);
        }
    }

    fn on_access_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _props: &mut PropertiesMut<'_>,
        event: &AccessEvent,
    ) {
        if self.selected_option.is_some() && Activation::access(ctx, event) {
            ctx.request_focus();
            self.toggle_selector_layer(ctx);
        }
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        self.activation.update(event);
        match event {
            Update::WidgetAdded => {
                ctx.mutate_self_later::<Self>(|mut selector| Self::update_label(&mut selector));
            }
            Update::DisabledChanged(true)
            | Update::StashedChanged(true)
            | Update::FocusChanged(false) => {
                if let Some(id) = ctx.get_attached_layer::<SelectorMenu>() {
                    ctx.remove_layer(id);
                }
                ctx.request_paint_only();
            }
            Update::HoveredChanged(_)
            | Update::ActiveChanged(_)
            | Update::FocusChanged(true)
            | Update::DisabledChanged(false) => {
                ctx.request_paint_only();
            }
            _ => {}
        }
    }

    fn compose(&mut self, ctx: &mut ComposeCtx<'_>) {
        if let Some(menu) = ctx.get_attached_layer::<SelectorMenu>() {
            let anchor = ctx.window_transform().transform_rect_bbox(ctx.border_box());
            if self.popup_anchor != Some(anchor) {
                self.popup_anchor = Some(anchor);
                ctx.reposition_layer(menu, LayerPlacement::Popup(anchor));
            }
        } else {
            self.popup_anchor = None;
        }
    }

    fn accessibility_role(&self) -> Role {
        Role::ComboBox
    }

    fn accessibility(
        &mut self,
        ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        if let Some(index) = self.selected_option
            && let Some(value) = self.options.get(index)
        {
            node.add_action(accesskit::Action::Click);
            node.set_value(value.clone());
        }
        let layer = ctx.get_attached_layer::<SelectorMenu>();
        node.set_expanded(layer.is_some());
        if let Some(layer) = layer {
            node.set_controls(vec![layer.into()]);
            if let Some((menu, option)) = self.active_option
                && menu == layer
            {
                node.set_active_descendant(option.into());
            }
        }
    }

    fn propagates_pointer_interaction(&self) -> bool {
        false
    }

    fn accepts_focus(&self) -> bool {
        // Selectors can be tab-focused...
        true
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("Selector", id = id.trace())
    }
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::NewWidget;
    use crate::testing::TestHarness;
    use crate::theme::test_property_set;

    fn attached<W: Widget + crate::core::FromDynWidget>(
        harness: &TestHarness<W>,
        id: WidgetId,
    ) -> Option<WidgetId> {
        harness
            .get_widget_with_id(id)?
            .ctx()
            .get_attached_layer::<SelectorMenu>()
    }

    #[test]
    fn render_root_owns_selector_layers_without_host_signal_dispatch() {
        use crate::app::{RenderDiagnostics, RenderRoot, RenderRootOptions, WindowSizePolicy};
        use crate::dpi::PhysicalSize;
        use crate::widgets::SizedBox;
        use std::sync::Arc;

        let selector = Selector::new(vec!["A".into(), "B".into()]).prepare();
        let id = selector.id();
        let mut root = RenderRoot::new(
            SizedBox::new(selector).prepare(),
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(test_property_set()),
                diagnostics: RenderDiagnostics::default(),
                font_context: crate::testing::test_font_context(),
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(160, 100),
                scale_factor: 1.0,
            },
        );
        assert!(root.focus_on(Some(id)), "selector accepts focus");
        root.handle_text_event(&TextEvent::key_down(Key::Named(NamedKey::Enter)));
        let menu = root
            .get_widget(id)
            .unwrap()
            .ctx()
            .get_attached_layer::<SelectorMenu>()
            .unwrap();
        assert_eq!(
            root.get_layer_root(1).unwrap().id(),
            menu,
            "the root registers its own popup"
        );
        root.handle_text_event(&TextEvent::key_down(Key::Named(NamedKey::Escape)));
        assert!(
            root.get_layer_root(1).is_none(),
            "escape removes the popup without driver intervention"
        );
        assert!(
            !root.has_widget(menu),
            "the removed popup is no longer registered"
        );
        root.handle_text_event(&TextEvent::key_down(Key::Named(NamedKey::Enter)));
        let menu = root.get_layer_root(1).unwrap().id();
        root.edit_widget(id, |mut selector: WidgetMut<'_, Selector>| {
            Selector::set_options(&mut selector, vec!["replacement".into()]);
        })
        .unwrap();
        assert!(
            !root.has_widget(menu),
            "owner mutation closes its attached layer"
        );
        assert!(
            root.get_widget(id)
                .unwrap()
                .ctx()
                .get_attached_layer::<SelectorMenu>()
                .is_none(),
            "attachment bookkeeping is cleared"
        );
        root.handle_text_event(&TextEvent::key_down(Key::Named(NamedKey::Enter)));
        let menu = root.get_layer_root(1).unwrap().id();
        root.edit_content_root(|mut owner: WidgetMut<'_, SizedBox>| {
            SizedBox::remove_child(&mut owner);
        })
        .unwrap();
        assert!(
            !root.has_widget(id),
            "owner was removed from the widget tree"
        );
        assert!(
            !root.has_widget(menu),
            "owner deletion removes attached layers without a host callback"
        );
    }

    #[test]
    fn empty_and_invalid_selections_never_create_phantom_options() {
        assert!(matches!(
            Selector::new(vec![]).with_selected_option(0),
            Err(InvalidSelection { index: 0, len: 0 })
        ));
        let mut harness = TestHarness::create_with_size(
            test_property_set(),
            Selector::new(vec![]).prepare(),
            (200, 60),
        );
        let id = harness.root_id();
        harness.accessibility_click_on(id);
        assert_eq!(attached(&harness, id), None);
        assert_eq!(harness.root_widget().unwrap().selected_option(), None);
        harness
            .edit_root_widget(|mut selector| {
                assert_eq!(
                    Selector::select_option(&mut selector, 0),
                    Err(InvalidSelection { index: 0, len: 0 })
                );
                Selector::set_options(&mut selector, vec!["A".into(), "B".into()]);
                Selector::select_option(&mut selector, 1).unwrap();
                assert_eq!(
                    Selector::select_option(&mut selector, usize::MAX),
                    Err(InvalidSelection {
                        index: usize::MAX,
                        len: 2
                    })
                );
                assert_eq!(selector.widget.selected_option(), Some(1));
            })
            .unwrap();
        let _ = harness.redraw();
        assert_eq!(harness.access_node(id).unwrap().data().value(), Some("B"));
        harness
            .edit_root_widget(|mut selector| Selector::set_options(&mut selector, vec![]))
            .unwrap();
        let _ = harness.redraw();
        assert_eq!(harness.root_widget().unwrap().selected_option(), None);
        assert!(
            !harness
                .access_node(id)
                .unwrap()
                .data()
                .supports_action(accesskit::Action::Click)
        );
    }

    #[test]
    fn menu_accessibility_and_owner_lifecycle() {
        use crate::widgets::SizedBox;

        let selector = Selector::new(vec!["A".into(), "B".into()]).prepare();
        let id = selector.id();
        let mut harness = TestHarness::create_with_size(
            test_property_set(),
            SizedBox::new(selector).prepare(),
            (200, 200),
        );
        harness.accessibility_click_on(id);
        let first = attached(&harness, id).unwrap();
        let item = harness.get_widget_with_id(first).unwrap().children()[1].id();
        let _ = harness.redraw();
        assert_eq!(
            harness.access_node(id).unwrap().data().is_expanded(),
            Some(true)
        );

        harness.accessibility_click_on(item);
        assert_eq!(
            harness.pop_action::<SelectionChanged>().unwrap(),
            Some((
                SelectionChanged {
                    selected_content: "B".into(),
                    index: 1
                },
                id
            ))
        );
        assert!(harness.get_widget_with_id(first).is_none());
        assert_eq!(attached(&harness, id), None);
        let _ = harness.redraw();
        assert_eq!(harness.access_node(id).unwrap().data().value(), Some("B"));
        assert_eq!(
            harness.access_node(id).unwrap().data().is_expanded(),
            Some(false)
        );

        harness.accessibility_click_on(id);
        let second = attached(&harness, id).unwrap();
        harness
            .edit_widget_with_id(id, |mut widget| {
                Selector::set_options(
                    &mut widget.try_downcast::<Selector>().unwrap(),
                    vec!["C".into()],
                );
            })
            .unwrap();
        assert!(harness.get_widget_with_id(second).is_none());
        harness.accessibility_click_on(item);
        assert!(harness.pop_action_erased().is_none());

        harness.accessibility_click_on(id);
        let third = attached(&harness, id).unwrap();
        harness
            .edit_widget_with_id(id, |mut widget| widget.ctx.set_disabled(true))
            .unwrap();
        assert!(harness.get_widget_with_id(third).is_none());
        harness
            .edit_widget_with_id(id, |mut widget| widget.ctx.set_disabled(false))
            .unwrap();

        harness.accessibility_click_on(id);
        let fourth = attached(&harness, id).unwrap();
        harness
            .edit_root_widget(|mut root| SizedBox::remove_child(&mut root))
            .unwrap();
        assert!(harness.get_widget_with_id(fourth).is_none());
    }

    #[test]
    fn menu_pointer_selection_requires_matching_press_and_release() {
        use crate::core::{PointerId, PointerInfo, PointerState, PointerType};
        use crate::dpi::PhysicalPosition;

        use crate::widgets::Flex;

        let selector = Selector::new(vec!["A".into(), "B".into()]).prepare();
        let id = selector.id();
        let mut harness = TestHarness::create_with_size(
            test_property_set(),
            Flex::column().with_fixed(selector).prepare(),
            (200, 200),
        );
        harness
            .mouse_click_on(id, Some(PointerButton::Primary))
            .unwrap();
        let menu = attached(&harness, id).unwrap();
        let items = harness
            .get_widget_with_id(menu)
            .unwrap()
            .children()
            .iter()
            .map(yarugc_ui_core::core::WidgetRef::id)
            .collect::<Vec<_>>();
        // A different contact cannot finish the menu's captured press.
        harness.mouse_move_to(items[0]).unwrap();
        harness.mouse_button_press(Some(PointerButton::Primary));
        assert_eq!(harness.pointer_capture_target_id(), Some(menu));
        let position = harness
            .get_widget_with_id(items[0])
            .unwrap()
            .ctx()
            .bounding_box()
            .center();
        harness.process_pointer_event(&PointerEvent::Up(PointerButtonEvent {
            pointer: PointerInfo {
                pointer_id: PointerId::new(77),
                persistent_device_id: None,
                pointer_type: PointerType::Touch,
            },
            button: Some(PointerButton::Primary),
            state: PointerState {
                position: PhysicalPosition::new(position.x, position.y),
                ..Default::default()
            },
        }));
        assert_eq!(harness.pointer_capture_target_id(), Some(menu));
        assert!(harness.pop_action_erased().is_none());
        harness.mouse_move_to(items[1]).unwrap();
        harness.mouse_button_release(Some(PointerButton::Primary));
        assert!(harness.pop_action_erased().is_none());

        harness.mouse_move_to(items[0]).unwrap();
        harness.mouse_button_press(Some(PointerButton::Primary));
        harness.mouse_move_to(items[1]).unwrap();
        harness.mouse_button_release(Some(PointerButton::Primary));
        assert!(harness.pop_action_erased().is_none());
        assert_eq!(attached(&harness, id), Some(menu));

        harness
            .mouse_click_on(items[1], Some(PointerButton::Primary))
            .unwrap();
        assert_eq!(
            harness.pop_action::<SelectionChanged>().unwrap(),
            Some((
                SelectionChanged {
                    selected_content: "B".into(),
                    index: 1
                },
                id
            ))
        );
        assert_eq!(attached(&harness, id), None);

        harness
            .mouse_click_on(id, Some(PointerButton::Primary))
            .unwrap();
        assert!(attached(&harness, id).is_some());
        harness
            .mouse_click_on(id, Some(PointerButton::Primary))
            .unwrap();
        assert_eq!(attached(&harness, id), None);
    }

    #[test]
    fn popup_flips_clips_scrolls_and_tracks_transformed_anchor() {
        use crate::kurbo::{Point, Size};
        use crate::properties::Dimensions;
        use crate::testing::ModularWidget;

        let options = (0..32).map(|i| format!("Option {i}")).collect();
        let selector = Selector::new(options)
            .with_selected_option(20)
            .unwrap()
            .prepare()
            .with_props(Dimensions::fixed(90.px(), 25.px()));
        let id = selector.id();
        let root = ModularWidget::new_parent(selector)
            .layout_fn(|child, ctx, _, _| {
                ctx.run_layout(child, Size::new(90.0, 25.0));
                ctx.place_child(child, Point::new(95.0, 90.0));
            })
            .prepare();
        let mut harness = TestHarness::create_with_size(test_property_set(), root, (200, 120));
        harness.focus_on(Some(id));
        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::Enter)));
        let menu = attached(&harness, id).unwrap();
        let popup = harness.get_widget_with_id(menu).unwrap();
        let bounds = popup
            .ctx()
            .window_transform()
            .transform_rect_bbox(popup.ctx().border_box());
        assert!(bounds.x0 >= 0.0 && bounds.y0 >= 0.0);
        assert!(bounds.x1 <= 200.0 && bounds.y1 <= 90.0);
        let scrollbar = popup
            .children()
            .into_iter()
            .find(|child| child.downcast::<crate::widgets::ScrollBar>().is_some())
            .unwrap();
        let scrollbar_id = scrollbar.id();
        assert!(!scrollbar.ctx().is_stashed());
        let items = popup
            .children()
            .iter()
            .filter(|item| item.downcast::<crate::widgets::SelectorItem>().is_some())
            .map(yarugc_ui_core::core::WidgetRef::id)
            .collect::<Vec<_>>();
        let _ = harness.redraw();
        assert_eq!(
            harness.access_node(id).unwrap().data().active_descendant(),
            Some(items[20].into())
        );
        harness.mouse_move_to(items[20]).unwrap();
        assert!(harness.mouse_move_to(items[0]).is_err());

        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::Home)));
        harness.mouse_move_to(items[0]).unwrap();
        let bar = harness.get_widget_with_id(scrollbar_id).unwrap();
        let box_rect = bar.ctx().content_box();
        let end = bar
            .ctx()
            .local_to_window(Point::new(box_rect.center().x, box_rect.y1 - 1.0));
        harness.mouse_move(end);
        harness.mouse_button_press(Some(PointerButton::Primary));
        harness.mouse_button_release(Some(PointerButton::Primary));
        assert_eq!(harness.focused_widget_id(), Some(id));
        assert_eq!(attached(&harness, id), Some(menu));
        assert!(harness.pop_action_erased().is_none());
        harness.mouse_move_to(items[31]).unwrap();
        harness.scroll_into_view(items[0]);
        harness.mouse_move_to(items[0]).unwrap();
        harness.mouse_wheel(crate::kurbo::Vec2::new(0.0, -10000.0));
        harness.mouse_move_to(items[31]).unwrap();
        harness.scroll_into_view(items[0]);
        harness.mouse_move_to(items[0]).unwrap();
        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::PageDown)));
        let _ = harness.redraw();
        assert_ne!(
            harness.access_node(id).unwrap().data().active_descendant(),
            Some(items[0].into())
        );
        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::End)));
        harness.mouse_move_to(items[31]).unwrap();
        let _ = harness.redraw();
        assert_eq!(
            harness.access_node(id).unwrap().data().active_descendant(),
            Some(items[31].into())
        );

        verify_transformed_popup(&mut harness, id, menu, items[31]);
    }

    fn verify_transformed_popup(
        harness: &mut TestHarness<impl Widget>,
        id: WidgetId,
        menu: WidgetId,
        last_item: WidgetId,
    ) {
        use crate::core::WindowEvent;
        use crate::kurbo::Affine;
        // A transform on the owner itself moves the anchor to the top.
        harness
            .edit_widget_with_id(id, |mut widget| {
                widget.ctx.set_transform(Affine::translate((-80.0, -80.0)));
            })
            .unwrap();
        let popup = harness.get_widget_with_id(menu).unwrap();
        let bounds = popup
            .ctx()
            .window_transform()
            .transform_rect_bbox(popup.ctx().border_box());
        assert!(bounds.y0 >= 35.0 && bounds.y1 <= 120.0);
        harness.process_window_event(WindowEvent::Resize((160, 100).into()));
        let popup = harness.get_widget_with_id(menu).unwrap();
        let bounds = popup
            .ctx()
            .window_transform()
            .transform_rect_bbox(popup.ctx().border_box());
        assert!(bounds.x1 <= 160.0 && bounds.y1 <= 100.0);
        harness.mouse_move_to(last_item).unwrap();
        harness
            .mouse_click_on(last_item, Some(PointerButton::Primary))
            .unwrap();
        assert_eq!(
            harness.pop_action::<SelectionChanged>().unwrap(),
            Some((
                SelectionChanged {
                    selected_content: "Option 31".into(),
                    index: 31
                },
                id
            ))
        );
    }

    #[test]
    fn keyboard_preview_commits_only_on_activation_and_closes_on_focus_loss() {
        use crate::widgets::{Button, Flex};

        let selector = Selector::new(vec!["A".into(), "B".into(), "C".into()]).prepare();
        let id = selector.id();
        let other = Button::with_text("Other").prepare();
        let other_id = other.id();
        let mut harness = TestHarness::create_with_size(
            test_property_set(),
            Flex::column()
                .with_fixed(selector)
                .with_fixed(other)
                .prepare(),
            (200, 240),
        );
        harness.focus_on(Some(id));

        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::ArrowDown)));
        let menu = attached(&harness, id).unwrap();
        let items = harness
            .get_widget_with_id(menu)
            .unwrap()
            .children()
            .iter()
            .map(yarugc_ui_core::core::WidgetRef::id)
            .collect::<Vec<_>>();
        let _ = harness.redraw();
        assert_eq!(
            harness
                .access_node(menu)
                .unwrap()
                .data()
                .active_descendant(),
            Some(items[0].into())
        );
        assert_eq!(
            harness.access_node(items[0]).unwrap().data().is_selected(),
            Some(true)
        );

        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::End)));
        let _ = harness.redraw();
        assert_eq!(
            harness
                .access_node(menu)
                .unwrap()
                .data()
                .active_descendant(),
            Some(items[2].into())
        );
        assert_eq!(harness.access_node(id).unwrap().data().value(), Some("A"));
        assert!(harness.pop_action_erased().is_none());
        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::Escape)));
        assert!(attached(&harness, id).is_none());

        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::Enter)));
        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::End)));
        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::ArrowUp)));
        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::Enter)));
        assert_eq!(
            harness.pop_action::<SelectionChanged>().unwrap(),
            Some((
                SelectionChanged {
                    selected_content: "B".into(),
                    index: 1
                },
                id
            )),
        );
        assert!(attached(&harness, id).is_none());
        assert_eq!(harness.focused_widget_id(), Some(id));

        harness.process_text_event(&TextEvent::key_down(Key::Named(NamedKey::Enter)));
        let menu = attached(&harness, id).unwrap();
        harness.focus_on(Some(other_id));
        assert!(attached(&harness, id).is_none());
        assert!(harness.get_widget_with_id(menu).is_none());
        assert!(harness.pop_action_erased().is_none());
    }

    #[test]
    fn with_selected_option() {
        let options = vec!["Blue and black".into(), "White and gold".into()];
        let selector = Selector::new(options).with_selected_option(1).unwrap();
        let mut harness = TestHarness::create_with_size(
            test_property_set(),
            NewWidget::new(selector),
            (200_u32, 60_u32),
        );

        harness
            .edit_root_widget(|mut selector| {
                let label = Selector::child_mut(&mut selector).unwrap();
                assert_eq!(&**label.widget.text(), "White and gold");
            })
            .unwrap();
    }
}
