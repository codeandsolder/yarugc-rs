// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use accesskit::Role;
use include_doc_path::include_doc_path;
use tracing::{Span, trace_span};

use crate::core::{
    ChildrenIds, CollectionWidget, LayoutCtx, MeasureCtx, NewWidget, NoAction, PropertiesRef,
    RegisterCtx, Widget, WidgetId, WidgetMut, WidgetPod,
};
use crate::kurbo::{Axis, Point, Size};
use crate::layout::{LayoutSize, LenReq, Length, SizeDef};

// TODO - Rename "active" widget to "visible" widget?
// Active already means something else.

/// A widget that displays only one of its children at a time.
///
/// This is useful for switching between multiple views while keeping
/// state loaded, such as in a tab stack.
///
/// The indexed stack acts as a simple container around the active child.
/// If there is no active child, it acts like a leaf node with no content.
#[doc = concat!(
    "![Indexed stack element showing only the fourth element in its children](",
    include_doc_path!("screenshots/indexed_stack_builder_new_widget.png"),
    ")",
)]
#[derive(Debug, Default)]
pub struct IndexedStack {
    children: Vec<WidgetPod<dyn Widget>>,
    // Note: active_child must be 0 if there are no children
    active_child: usize,
    // None means the structure changed and all child visibility needs synchronization.
    laid_out_active: Option<usize>,
}

// --- MARK: BUILDERS
impl IndexedStack {
    /// Creates a new stack with no children.
    #[must_use = "Use the returned value."]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder-style method to add a child widget.
    #[must_use = "Use the returned value."]
    pub fn with(mut self, child: NewWidget<impl Widget + ?Sized>) -> Self {
        self.children.push(child.erased().into_pod());
        self
    }

    /// Builder-style method to set the active child.
    ///
    /// Clamps the index to the last child, or zero for an empty stack.
    #[must_use = "Use the returned value."]
    pub fn with_active_child(mut self, idx: usize) -> Self {
        self.active_child = idx.min(self.children.len().saturating_sub(1));
        self
    }
}

// --- MARK: METHODS
impl IndexedStack {
    /// Returns the index of the currently active child.
    #[must_use = "Use the returned value."]
    pub const fn active_child(&self) -> usize {
        self.active_child
    }
}

// --- MARK: WIDGETMUT
impl IndexedStack {
    /// Sets the active child, accepting index zero for an empty stack.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid index, leaving the active child unchanged.
    pub fn set_active_child(
        this: &mut WidgetMut<'_, Self>,
        idx: usize,
    ) -> Result<(), crate::core::CollectionError> {
        if idx != 0 || !this.widget.children.is_empty() {
            crate::check_slot(idx, this.widget.children.len())?;
        }
        if this.widget.active_child != idx {
            this.widget.active_child = idx;
            this.ctx.request_layout();
        }
        Ok(())
    }
}

// --- MARK: COLLECTIONWIDGET
impl CollectionWidget<()> for IndexedStack {
    collection_accessors!(child => child.id());

    /// Appends a child widget to the collection.
    fn add(
        this: &mut WidgetMut<'_, Self>,
        child: NewWidget<impl Widget + ?Sized>,
        _params: impl Into<()>,
    ) {
        this.widget.children.push(child.erased().into_pod());
        this.widget.laid_out_active = None;
        this.ctx.children_changed();
    }

    /// Inserts a child widget at the given index.
    ///
    /// # Errors
    ///
    /// Returns an error if `idx` is larger than the number of children.
    fn insert(
        this: &mut WidgetMut<'_, Self>,
        idx: usize,
        child: NewWidget<impl Widget + ?Sized>,
        _params: impl Into<()>,
    ) -> Result<(), crate::core::CollectionError> {
        crate::check_insert_slot(idx, this.widget.children.len())?;
        let had_children = !this.widget.children.is_empty();
        this.widget.children.insert(idx, child.erased().into_pod());
        this.widget.laid_out_active = None;
        if had_children && this.widget.active_child >= idx {
            // adjust index to keep the same widget active
            this.widget.active_child += 1;
        }
        this.ctx.children_changed();
        Ok(())
    }

    /// Replaces the child widget at the given index.
    ///
    /// # Errors
    ///
    /// Returns an error if `idx` is out of bounds.
    fn set(
        this: &mut WidgetMut<'_, Self>,
        idx: usize,
        child: NewWidget<impl Widget + ?Sized>,
        _params: impl Into<()>,
    ) -> Result<(), crate::core::CollectionError> {
        crate::check_slot(idx, this.widget.children.len())?;
        let old_child =
            std::mem::replace(&mut this.widget.children[idx], child.erased().into_pod());
        this.widget.laid_out_active = None;
        this.ctx.remove_child(old_child);
        Ok(())
    }

    /// Not applicable.
    fn set_params(
        this: &mut WidgetMut<'_, Self>,
        idx: usize,
        _params: impl Into<()>,
    ) -> Result<(), crate::core::CollectionError> {
        crate::check_slot(idx, this.widget.children.len())
    }

    /// Swaps the index of two children.
    ///
    /// # Errors
    ///
    /// Returns an error if `a` or `b` are out of bounds.
    fn swap(
        this: &mut WidgetMut<'_, Self>,
        a: usize,
        b: usize,
    ) -> Result<(), crate::core::CollectionError> {
        crate::swap_slots(&mut this.widget.children, a, b)?;
        if a == b {
            return Ok(());
        }
        this.widget.laid_out_active = None;
        if this.widget.active_child == a {
            this.widget.active_child = b;
        } else if this.widget.active_child == b {
            this.widget.active_child = a;
        }
        this.ctx.children_changed();
        Ok(())
    }

    /// Removes the child at the given index.
    ///
    /// If the active child is removed, the first child in the stack will be selected as active.
    ///
    /// # Errors
    ///
    /// Returns an error if `idx` is out of bounds.
    fn remove(
        this: &mut WidgetMut<'_, Self>,
        idx: usize,
    ) -> Result<(), crate::core::CollectionError> {
        crate::check_slot(idx, this.widget.children.len())?;
        let child = this.widget.children.remove(idx);
        this.widget.laid_out_active = None;
        if idx == this.widget.active_child {
            // This is valid even if we are removing the last child,
            // since `active_child` must be 0 in that case
            this.widget.active_child = 0;
        } else if this.widget.active_child > idx {
            // correct the index to prevent the active element changing
            this.widget.active_child -= 1;
        }
        this.ctx.remove_child(child);
        Ok(())
    }

    /// Removes all children.
    fn clear(this: &mut WidgetMut<'_, Self>) {
        for child in this.widget.children.drain(..) {
            this.ctx.remove_child(child);
        }
        this.widget.active_child = 0; // 0 is valid for the childrenless case
        this.widget.laid_out_active = None;
    }
}

// --- MARK: IMPL WIDGET
impl Widget for IndexedStack {
    type Action = NoAction;

    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        for child in &mut self.children {
            ctx.register_child(child);
        }
    }

    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        axis: Axis,
        len_req: LenReq,
        cross_length: Option<Length>,
    ) -> Length {
        if self.children.is_empty() {
            Length::ZERO
        } else {
            let auto_length = len_req.into();
            let context_size = LayoutSize::maybe(axis.cross(), cross_length);

            ctx.compute_length(
                &self.children[self.active_child],
                auto_length,
                context_size,
                axis,
                cross_length,
            )
        }
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, size: Size) {
        if self.children.is_empty() {
            ctx.clear_baselines();
            return;
        }

        // Ordinary layout needs no visibility writes. Switching tabs with an
        // unchanged child list only touches the old and new active children.
        match self.laid_out_active.replace(self.active_child) {
            Some(previous) if previous != self.active_child => {
                ctx.set_stashed(&self.children[previous], true);
                ctx.set_stashed(&self.children[self.active_child], false);
            }
            None => {
                for (idx, child) in self.children.iter().enumerate() {
                    ctx.set_stashed(child, idx != self.active_child);
                }
            }
            Some(_) => {}
        }

        let child_size = ctx.compute_size(
            &self.children[self.active_child],
            SizeDef::fit(size),
            size.into(),
        );
        ctx.run_layout(&self.children[self.active_child], child_size);

        let child_origin = Point::ORIGIN;
        ctx.place_child(&self.children[self.active_child], child_origin);

        ctx.derive_baselines(&self.children[self.active_child]);
    }

    fn accessibility_role(&self) -> Role {
        Role::GenericContainer
    }

    fn children_ids(&self) -> ChildrenIds {
        self.children.iter().map(WidgetPod::id).collect()
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("IndexedStack", id = id.trace())
    }
}

// --- MARK: TESTS
#[cfg(test)]
mod tests {
    use super::*;
    use crate::properties::Dimensions;
    use crate::testing::{TestHarness, assert_render_snapshot};
    use crate::theme::test_property_set;
    use crate::widgets::Button;

    #[test]
    fn switching_and_structural_edits_keep_only_the_selected_child_visible() {
        use crate::layout::AsUnit;
        use crate::widgets::Label;

        let children = ["A", "B", "C"].map(|text| Label::new(text).prepare());
        let ids = children.each_ref().map(NewWidget::id);
        let [a, b, c] = children;
        let stack = IndexedStack::new()
            .with(a)
            .with(b)
            .with(c)
            .with_active_child(1)
            .prepare()
            .with_props(Dimensions::fixed(100.px(), 80.px()));
        let mut harness = TestHarness::create(test_property_set(), stack);
        let check = |harness: &TestHarness<IndexedStack>, active, visible: &[WidgetId]| {
            assert_eq!(harness.root_widget().unwrap().active_child(), active);
            let children = harness.root_widget().unwrap().children();
            let actual: Vec<_> = children
                .iter()
                .filter(|child| !child.ctx().is_stashed())
                .map(yarugc_ui_core::core::WidgetRef::id)
                .collect();
            assert_eq!(actual, visible);
        };
        check(&harness, 1, &[ids[1]]);
        harness
            .edit_root_widget(|mut stack| IndexedStack::set_active_child(&mut stack, 2).unwrap())
            .unwrap();
        check(&harness, 2, &[ids[2]]);
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::swap(&mut stack, 0, 2).unwrap();
                IndexedStack::insert(&mut stack, 0, Label::new("D").prepare(), ()).unwrap();
            })
            .unwrap();
        check(&harness, 1, &[ids[2]]);
        harness
            .edit_root_widget(|mut stack| IndexedStack::clear(&mut stack))
            .unwrap();
        check(&harness, 0, &[]);
        assert_eq!(harness.root_widget().unwrap().ctx().first_baseline(), 80.);
        assert_eq!(harness.root_widget().unwrap().ctx().last_baseline(), 80.);
    }

    #[test]
    fn test_indexed_stack_basics() {
        let widget = IndexedStack::new().prepare();
        let mut harness = TestHarness::create_with_size(test_property_set(), widget, (50, 50));

        assert_render_snapshot!(harness, "indexed_stack_empty");

        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::add(
                    &mut stack,
                    Button::with_text("A")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                );
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_single");

        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::add(
                    &mut stack,
                    Button::with_text("B")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                );
                IndexedStack::add(
                    &mut stack,
                    Button::with_text("C")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                );
                IndexedStack::add(
                    &mut stack,
                    Button::with_text("D")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                );
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_single"); // the active child should not change

        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::set_active_child(&mut stack, 2).unwrap();
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_many_2");
    }

    #[test]
    fn test_widget_removal_and_modification() {
        let widget = IndexedStack::new()
            .with(
                Button::with_text("A")
                    .prepare()
                    .with_props(Dimensions::STRETCH),
            )
            .with(
                Button::with_text("B")
                    .prepare()
                    .with_props(Dimensions::STRETCH),
            )
            .with(
                Button::with_text("C")
                    .prepare()
                    .with_props(Dimensions::STRETCH),
            )
            .with_active_child(1)
            .prepare();
        let mut harness = TestHarness::create_with_size(test_property_set(), widget, (50, 50));
        // Snapshot with the single widget.
        assert_render_snapshot!(harness, "indexed_stack_initial_builder");

        // Remove the first (inactive) widget
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::remove(&mut stack, 0).unwrap();
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_initial_builder"); // Should not be changed

        // Now remove the active widget
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::remove(&mut stack, 0).unwrap();
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_builder_removed_widget");

        // Add another widget at the end
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::add(
                    &mut stack,
                    Button::with_text("D")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                );
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_builder_removed_widget"); // Should not change

        // Make it active
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::set_active_child(&mut stack, 1).unwrap();
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_builder_new_widget");

        // Insert back the first two at the start
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::insert(
                    &mut stack,
                    0,
                    Button::with_text("A")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                )
                .unwrap();
                IndexedStack::insert(
                    &mut stack,
                    1,
                    Button::with_text("B")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                )
                .unwrap();
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_builder_new_widget"); // Should not change

        // Reset original active index
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::set_active_child(&mut stack, 1).unwrap();
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_initial_builder");

        // Change the active widget
        harness
            .edit_root_widget(|mut stack| {
                IndexedStack::set(
                    &mut stack,
                    1,
                    Button::with_text("D")
                        .prepare()
                        .with_props(Dimensions::STRETCH),
                    (),
                )
                .unwrap();
            })
            .unwrap();
        assert_render_snapshot!(harness, "indexed_stack_builder_new_widget");
    }
}
