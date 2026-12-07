// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::ops::DerefMut as _;

use wasm_bindgen::UnwrapThrowExt;

use crate::core::{AnyElement, SuperElement, ViewElement};
use crate::{AnyNode, DomNode, ViewCtx};

/// A container, which holds the actual DOM node, and associated props, such as attributes or classes.
///
/// These attributes are not directly set on the DOM node to avoid mutating or reading from the DOM tree unnecessarily, and to have more control over the whole update flow.
pub struct Pod<N: DomNode> {
    /// The concrete DOM node retained by this view.
    pub node: N,
    /// Creation, hydration and pending-property-update flags.
    pub flags: PodFlags,
    /// Retained property state for the node.
    pub props: N::Props,
}

impl<N: DomNode> std::fmt::Debug for Pod<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pod")
            .field("node_type", &std::any::type_name::<N>())
            .field("props_type", &std::any::type_name::<N::Props>())
            .field("flags", &self.flags)
            .finish_non_exhaustive()
    }
}

/// Type-erased [`Pod`], it's used for example as intermediate representation for children of a DOM node
pub type AnyPod = Pod<Box<dyn AnyNode>>;

impl<N: DomNode> Pod<N> {
    /// Associate a concrete node with its retained properties and lifecycle flags.
    pub const fn new(node: N, props: N::Props, flags: PodFlags) -> Self {
        Self { node, flags, props }
    }

    /// Erases the type of this [`Pod`] and applies props if necessary.
    pub fn into_any_pod(mut pod: Self) -> AnyPod {
        pod.apply_changes();
        Pod {
            node: Box::new(pod.node),
            props: Box::new(pod.props),
            flags: pod.flags,
        }
    }

    /// Applies props and cleans flags.
    pub(crate) fn apply_changes(&mut self) {
        if self.flags.needs_update() {
            self.node.apply_props(&mut self.props, &mut self.flags);
        }
        self.flags.clear();
    }
}

impl AnyPod {
    pub(crate) fn as_mut<'a>(
        &'a mut self,
        parent: impl Into<Option<&'a web_sys::Node>>,
        was_removed: bool,
    ) -> PodMut<'a, Box<dyn AnyNode>> {
        PodMut::new(
            &mut self.node,
            &mut self.props,
            &mut self.flags,
            parent.into(),
            was_removed,
        )
    }
}

impl<N: DomNode> ViewElement for Pod<N> {
    type Mut<'a> = PodMut<'a, N>;
}

impl<N: DomNode> SuperElement<Pod<N>, ViewCtx> for AnyPod {
    fn upcast(_ctx: &mut ViewCtx, child: Pod<N>) -> Self {
        Pod::into_any_pod(child)
    }

    fn with_downcast_val<R>(
        mut this: Self::Mut<'_>,
        f: impl FnOnce(PodMut<'_, N>) -> R,
    ) -> (Self::Mut<'_>, Option<R>) {
        let ret = this.try_downcast().map(f);
        (this, ret)
    }
}

impl<N: DomNode> AnyElement<Pod<N>, ViewCtx> for AnyPod {
    fn replace_inner(this: Self::Mut<'_>, mut child: Pod<N>) -> Self::Mut<'_> {
        child.apply_changes();
        if let Some(parent) = this.parent {
            parent
                .replace_child(child.node.as_ref(), this.node.as_ref())
                .unwrap_throw();
        }
        *this.node = Box::new(child.node);
        *this.props = Box::new(child.props);
        *this.flags = child.flags;
        this
    }
}

/// The mutable representation of [`Pod`].
///
/// This is a container which contains info of what has changed and provides mutable access to the underlying element and its props
/// When it's dropped all changes are applied to the underlying DOM node
pub struct PodMut<'a, N: DomNode> {
    /// Mutable access to the retained node.
    pub node: &'a mut N,
    /// Mutable access to the retained property state.
    pub props: &'a mut N::Props,
    /// Lifecycle flags shared with the owning pod.
    pub flags: &'a mut PodFlags,
    /// The containing node, if attached to one.
    pub parent: Option<&'a web_sys::Node>,
    /// Whether the element was removed during teardown; removed nodes skip property application.
    pub was_removed: bool,
    // Only the owning borrow applies changes; callers cannot disable drop reconciliation.
    is_reborrow: bool,
}

impl<N: DomNode> std::fmt::Debug for PodMut<'_, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PodMut")
            .field("node_type", &std::any::type_name::<N>())
            .field("props_type", &std::any::type_name::<N::Props>())
            .field("has_parent", &self.parent.is_some())
            .field("flags", &self.flags)
            .field("was_removed", &self.was_removed)
            .field("is_reborrow", &self.is_reborrow)
            .finish_non_exhaustive()
    }
}

impl<'a, N: DomNode> PodMut<'a, N> {
    /// Borrow a node and its state for a reconciliation pass. Changes are applied on drop unless the node was removed.
    pub const fn new(
        node: &'a mut N,
        props: &'a mut N::Props,
        flags: &'a mut PodFlags,
        parent: Option<&'a web_sys::Node>,
        was_removed: bool,
    ) -> Self {
        Self {
            node,
            props,
            flags,
            parent,
            was_removed,
            is_reborrow: false,
        }
    }

    /// Create a shorter-lived mutable borrow. Only the owning borrow applies changes when dropped.
    pub const fn reborrow_mut(&mut self) -> PodMut<'_, N> {
        PodMut {
            node: self.node,
            props: self.props,
            flags: self.flags,
            parent: self.parent,
            was_removed: self.was_removed,
            is_reborrow: true,
        }
    }

    pub(crate) fn apply_changes(&mut self) {
        if self.flags.needs_update() {
            self.node.apply_props(self.props, self.flags);
        }
        self.flags.clear();
    }
}

impl PodMut<'_, Box<dyn AnyNode>> {
    fn try_downcast<N: DomNode>(&mut self) -> Option<PodMut<'_, N>> {
        Some(PodMut::new(
            self.node.deref_mut().as_any_mut().downcast_mut()?,
            self.props.downcast_mut()?,
            self.flags,
            self.parent,
            self.was_removed,
        ))
    }
}

impl<N: DomNode> Drop for PodMut<'_, N> {
    fn drop(&mut self) {
        if self.is_reborrow || self.was_removed {
            return;
        }
        self.apply_changes();
    }
}

impl<T, N: AsRef<T> + DomNode> AsRef<T> for Pod<N> {
    fn as_ref(&self) -> &T {
        <N as AsRef<T>>::as_ref(&self.node)
    }
}

impl<T, N: AsRef<T> + DomNode> AsRef<T> for PodMut<'_, N> {
    fn as_ref(&self) -> &T {
        <N as AsRef<T>>::as_ref(self.node)
    }
}

// TODO maybe use bitflags for this, but not sure if it's worth it to pull the dependency in just for this.
/// General flags describing the current state of the element (in hydration, was created, needs update (in general for optimization))
pub struct PodFlags(u8);

impl std::fmt::Debug for PodFlags {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PodFlags")
            .field("created", &self.was_created())
            .field("hydrating", &self.in_hydration())
            .field("needs_update", &self.needs_update())
            .finish_non_exhaustive()
    }
}

impl PodFlags {
    const IN_HYDRATION: u8 = 1 << 0;
    const WAS_CREATED: u8 = 1 << 1;
    const NEEDS_UPDATE: u8 = 1 << 2;

    /// Flags for a newly constructed or hydrated node. Hydration preserves
    /// existing DOM properties until later reconciliation.
    #[must_use = "Retain the initial flags with the node."]
    pub const fn new(in_hydration: bool) -> Self {
        if in_hydration {
            Self(Self::WAS_CREATED | Self::IN_HYDRATION)
        } else {
            Self(Self::WAS_CREATED)
        }
    }

    /// This should only be used in tests, other than within the element props
    pub(crate) const fn clear(&mut self) {
        self.0 = 0;
    }

    /// Whether the current element was just created, this is usually `true` within `View::build`, but can also happen, e.g. within a `OneOf` variant change.
    #[must_use = "Use the flag to determine which updates are necessary."]
    pub const fn was_created(&self) -> bool {
        self.0 & Self::WAS_CREATED != 0
    }

    /// Whether the current element is within a hydration context, that could e.g. happen when inside a [`Templated`](crate::Templated) view.
    #[must_use = "Use the flag to determine which updates are necessary."]
    pub const fn in_hydration(&self) -> bool {
        self.0 & Self::IN_HYDRATION != 0
    }

    /// Whether the current element generally needs to be updated, this serves as cheap preliminary check whether anything changed at all.
    #[must_use = "Use the flag to determine which updates are necessary."]
    pub const fn needs_update(&self) -> bool {
        self.0 & Self::NEEDS_UPDATE != 0
    }

    /// This should be called as soon as anything has changed for the current element (except children, as they're handled within the element views).
    pub const fn set_needs_update(&mut self) {
        self.0 |= Self::NEEDS_UPDATE;
    }
}
