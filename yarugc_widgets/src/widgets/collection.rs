// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared structural editing of ordered widget slots.
//!
//! Layout-specific metadata is updated by the owning widget. Registration,
//! retirement, bounds validation and invalidation are owned here.

use crate::core::{
    ChildrenIds, CollectionError, FromDynWidget, NewWidget, RegisterCtx, Widget, WidgetMut,
    WidgetPod,
};

pub(super) trait ChildSlot {
    fn widget(&self) -> Option<&WidgetPod<dyn Widget>>;
    fn widget_mut(&mut self) -> Option<&mut WidgetPod<dyn Widget>>;
    fn into_widget(self) -> Option<WidgetPod<dyn Widget>>;
}

impl ChildSlot for WidgetPod<dyn Widget> {
    fn widget(&self) -> Option<&WidgetPod<dyn Widget>> {
        Some(self)
    }

    fn widget_mut(&mut self) -> Option<&mut WidgetPod<dyn Widget>> {
        Some(self)
    }

    fn into_widget(self) -> Option<WidgetPod<dyn Widget>> {
        Some(self)
    }
}

/// A successful structural change, after the slot list has been updated.
#[derive(Debug)]
pub(super) enum Edit {
    Insert(usize),
    Replace,
    Swap(usize, usize),
    Remove(usize),
    Clear,
}

pub(super) trait SlotCollection: Widget + Sized {
    type Slot: ChildSlot;
    type Params;

    fn slots(&self) -> &[Self::Slot];
    fn slots_mut(&mut self) -> &mut Vec<Self::Slot>;
    fn make_slot(child: NewWidget<impl Widget + ?Sized>, params: Self::Params) -> Self::Slot;

    fn edited(&mut self, _edit: Edit) {}
}

pub(super) fn len<C: SlotCollection>(collection: &C) -> usize {
    collection.slots().len()
}

pub(super) fn get_mut<'t, C: SlotCollection, W: Widget + FromDynWidget + ?Sized>(
    this: &'t mut WidgetMut<'_, C>,
    index: usize,
) -> Option<WidgetMut<'t, W>> {
    this.ctx
        .get_mut(this.widget.slots().get(index)?.widget()?.id())
}

fn insert_valid<C: SlotCollection>(this: &mut WidgetMut<'_, C>, index: usize, slot: C::Slot) {
    let has_widget = slot.widget().is_some();
    this.widget.slots_mut().insert(index, slot);
    this.widget.edited(Edit::Insert(index));
    if has_widget {
        this.ctx.children_changed();
    } else {
        this.ctx.request_layout();
    }
}

pub(super) fn append<C: SlotCollection>(this: &mut WidgetMut<'_, C>, slot: C::Slot) {
    let index = len(this.widget);
    insert_valid(this, index, slot);
}

pub(super) fn insert<C: SlotCollection>(
    this: &mut WidgetMut<'_, C>,
    index: usize,
    slot: impl FnOnce() -> C::Slot,
) -> Result<(), CollectionError> {
    crate::check_insert_slot(index, len(this.widget))?;
    insert_valid(this, index, slot());
    Ok(())
}

pub(super) fn replace<C: SlotCollection>(
    this: &mut WidgetMut<'_, C>,
    index: usize,
    slot: impl FnOnce() -> C::Slot,
) -> Result<(), CollectionError> {
    crate::check_slot(index, len(this.widget))?;
    let slot = slot();
    let has_widget = slot.widget().is_some();
    let old = std::mem::replace(&mut this.widget.slots_mut()[index], slot);
    this.widget.edited(Edit::Replace);
    if let Some(old) = old.into_widget() {
        this.ctx.remove_child(old);
    } else if has_widget {
        this.ctx.children_changed();
    } else {
        this.ctx.request_layout();
    }
    Ok(())
}

pub(super) fn swap<C: SlotCollection>(
    this: &mut WidgetMut<'_, C>,
    a: usize,
    b: usize,
) -> Result<(), CollectionError> {
    crate::swap_slots(this.widget.slots_mut(), a, b)?;
    if a != b {
        this.widget.edited(Edit::Swap(a, b));
        this.ctx.children_changed();
    }
    Ok(())
}

pub(super) fn remove<C: SlotCollection>(
    this: &mut WidgetMut<'_, C>,
    index: usize,
) -> Result<(), CollectionError> {
    crate::check_slot(index, len(this.widget))?;
    let old = this.widget.slots_mut().remove(index);
    this.widget.edited(Edit::Remove(index));
    if let Some(old) = old.into_widget() {
        this.ctx.remove_child(old);
    } else {
        this.ctx.request_layout();
    }
    Ok(())
}

pub(super) fn clear<C: SlotCollection>(this: &mut WidgetMut<'_, C>) {
    if len(this.widget) == 0 {
        return;
    }
    let mut removed_widget = false;
    for old in this
        .widget
        .slots_mut()
        .drain(..)
        .filter_map(ChildSlot::into_widget)
    {
        this.ctx.remove_child(old);
        removed_widget = true;
    }
    this.widget.edited(Edit::Clear);
    if !removed_widget {
        this.ctx.request_layout();
    }
}

pub(super) fn register<C: SlotCollection>(collection: &mut C, ctx: &mut RegisterCtx<'_>) {
    for child in collection
        .slots_mut()
        .iter_mut()
        .filter_map(ChildSlot::widget_mut)
    {
        ctx.register_child(child);
    }
}

pub(super) fn children_ids<C: SlotCollection>(collection: &C) -> ChildrenIds {
    collection
        .slots()
        .iter()
        .filter_map(ChildSlot::widget)
        .map(WidgetPod::id)
        .collect()
}
