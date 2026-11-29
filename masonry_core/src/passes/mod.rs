// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Internal passes run by Masonry every frame.
//!
//! See the [passes documentation](crate::doc::pass_system) for more information.
//!
//! This file includes utility functions used by multiple passes.

use tracing::span::EnteredSpan;
use tree_arena::{ArenaMut, ArenaMutList};

use crate::core::{Widget, WidgetArena, WidgetArenaNode, WidgetId, WidgetState};

pub(crate) mod accessibility;
pub(crate) mod action;
pub(crate) mod anim;
pub(crate) mod compose;
pub(crate) mod event;
pub(crate) mod layout;
pub(crate) mod mutate;
pub(crate) mod paint;
pub(crate) mod update;

#[must_use = "Span will be immediately closed if dropped"]
pub(crate) fn enter_span_if(enabled: bool, state: &WidgetState) -> Option<EnteredSpan> {
    enabled.then(|| enter_span(state))
}

#[must_use = "Span will be immediately closed if dropped"]
pub(crate) fn enter_span(state: &WidgetState) -> EnteredSpan {
    state.trace_span.clone().entered()
}

pub(crate) fn recurse_on_children(
    id: WidgetId,
    widget: &dyn Widget,
    mut children: ArenaMutList<'_, WidgetArenaNode>,
    mut callback: impl FnMut(ArenaMut<'_, WidgetArenaNode>),
) {
    let parent_id = id;

    for child_id in widget.children_ids() {
        let Some(node) = children.item_mut(child_id) else {
            let parent_name = widget.short_type_name();
            debug_panic!(
                "Error in '{parent_name}' {parent_id}: cannot find child {child_id} returned by children_ids()"
            );
            continue;
        };

        callback(node);
    }
}

pub(crate) fn merge_state_up(arena: &mut WidgetArena, widget_id: WidgetId) {
    let parent_id = arena.parent_of(widget_id);

    let Some(parent_id) = parent_id else {
        // We've reached the root
        return;
    };

    let Some(parent_node_mut) = arena.nodes.find_mut(parent_id) else {
        return;
    };
    let Some(child_node) = parent_node_mut.children.item(widget_id) else {
        return;
    };

    parent_node_mut.item.state.merge_up(&child_node.item.state);
}

/// Opt-in tracing for passes that visit many widgets.
///
/// Disabled by default because per-widget spans can be expensive. The host
/// selects these independently of the tracing subscriber's filtering policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassTracing(u8);

/// A traversal for which the host may enable per-widget spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TracePass {
    /// Register and update the widget tree.
    UpdateTree = 1 << 0,
    /// Update animations.
    Anim = 1 << 1,
    /// Measure and lay out widgets.
    Layout = 1 << 2,
    /// Compose widget transforms.
    Compose = 1 << 3,
    /// Generate paint content.
    Paint = 1 << 4,
    /// Build accessibility updates.
    Access = 1 << 5,
}

impl PassTracing {
    /// Enable all supported per-widget spans.
    pub const ALL: Self = Self(
        TracePass::UpdateTree as u8
            | TracePass::Anim as u8
            | TracePass::Layout as u8
            | TracePass::Compose as u8
            | TracePass::Paint as u8
            | TracePass::Access as u8,
    );

    /// Enable a specific traversal.
    #[must_use = "Use the updated pass tracing selection."]
    pub const fn with(mut self, pass: TracePass) -> Self {
        self.0 |= pass as u8;
        self
    }

    /// Check whether a traversal emits detailed spans.
    #[must_use = "Use the selected tracing policy."]
    pub const fn enabled(self, pass: TracePass) -> bool {
        self.0 & pass as u8 != 0
    }
}
