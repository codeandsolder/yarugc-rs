// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use crate::environment::Environment;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// An identifier used to differentiate between the direct children of a [`View`].
///
/// These are [`u64`] backed identifiers, which will be added to the "view path" in
/// [`View::build`] and [`View::rebuild`] (and their [`ViewSequence`](crate::ViewSequence) counterparts),
/// and removed from the start of the path if necessary in [`View::message`].
/// The value of `ViewId`s are only meaningful for the `View` or `ViewSequence` added them
/// to the path, and can be used to store indices and/or generations.
///
/// [`View`]: crate::View
/// [`View::build`]: crate::View::build
/// [`View::rebuild`]: crate::View::rebuild
/// [`View::message`]: crate::View::message
// TODO: maybe also provide debugging information to give e.g. a useful stack trace?
// TODO: Rethink name, as 'Id' suggests global uniqueness
pub struct ViewId(u64);

impl ViewId {
    /// Create a new `ViewId` with the given value.
    #[must_use = "Retain the constructed routing identifier."]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Access the raw value of this id.
    #[must_use = "Use the raw routing identifier."]
    pub const fn routing_id(self) -> u64 {
        self.0
    }
}

/// Full-width routing generation for a retained child whose identity may be retired.
///
/// All replaceable view and sequence implementations share the same initial
/// identifier, retirement policy and stale-message check. The owning view
/// decides when the old identity is retired, after tearing down the old child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteGeneration(ViewId);

impl RouteGeneration {
    /// Initial generation of a newly allocated routing slot.
    pub const INITIAL: Self = Self(ViewId::new(0));

    /// Returns the identifier to append to the routing path.
    #[must_use = "Use the current generation to scope the child path."]
    pub const fn id(self) -> ViewId {
        self.0
    }

    /// Advances to a new incarnation of this routing slot.
    pub const fn advance(&mut self) {
        // A collision would require a message to survive 2^64 retirements
        // of the same child slot. Preserve the full width of the routing ID.
        self.0 = ViewId::new(self.0.routing_id().wrapping_add(1));
    }

    /// Consumes the next path component and checks whether it identifies this incarnation.
    #[must_use = "Dispatch only if the message belongs to the current generation."]
    pub fn accept(self, message: &mut crate::MessageCtx) -> bool {
        message.take_first() == Some(self.id())
    }
}

// TODO - Rename to ViewCtx

/// A tracker for view paths, used in [`View::build`] and [`View::rebuild`].
/// These paths are used for routing messages in [`View::message`].
///
/// Each `View` is expected to be implemented for one logical context type,
/// and this context may be used to store auxiliary data.
/// For example, this context could be used to store a mapping from the
/// id of widget to view path, to enable event routing.
///
/// [`View::build`]: crate::View::build
/// [`View::rebuild`]: crate::View::rebuild
/// [`View::message`]: crate::View::message
pub trait ViewPathTracker {
    /// Accesses the [`Environment`] associated with this context.
    ///
    /// I hope that we can remove the "context" generic entirely, and so this is here
    /// on a temporary basis.
    fn environment(&mut self) -> &mut Environment;
    /// Adds `id` to the end of current view path
    fn push_id(&mut self, id: ViewId);
    /// Removes the most recently `push`ed id from the current view path
    fn pop_id(&mut self);

    /// The path to the current view in the view tree
    fn view_path(&mut self) -> &[ViewId];

    /// Runs `builder` in a context with `id` pushed to the current view path
    fn with_id<R>(&mut self, id: ViewId, builder: impl FnOnce(&mut Self) -> R) -> R {
        self.push_id(id);
        let scope = PathScope(self);
        builder(scope.0)
    }
}

// Restore the path even when the builder exits through an unwind.
struct PathScope<'a, C: ViewPathTracker + ?Sized>(&'a mut C);

impl<C: ViewPathTracker + ?Sized> Drop for PathScope<'_, C> {
    fn drop(&mut self) {
        self.0.pop_id();
    }
}
