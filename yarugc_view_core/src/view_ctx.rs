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

/// Retained state for a child that may be absent and later recreated.
///
/// A mount and retirement each use the current incarnation's path. Once
/// retired, even a new child in the same slot cannot receive old messages.
pub struct OptionalRoute<T> {
    state: Option<T>,
    generation: RouteGeneration,
}

impl<T> core::fmt::Debug for OptionalRoute<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OptionalRoute")
            .field("state_type", &core::any::type_name::<T>())
            .field("is_mounted", &self.is_mounted())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl<T> Default for OptionalRoute<T> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<T> OptionalRoute<T> {
    /// An absent child with a fresh routing identity.
    #[must_use = "Retain the slot across child mount and retirement."]
    pub const fn empty() -> Self {
        Self {
            state: None,
            generation: RouteGeneration::INITIAL,
        }
    }

    /// Whether this slot currently owns a retained child state.
    #[must_use = "Use the slot's presence to decide whether to build or rebuild."]
    pub const fn is_mounted(&self) -> bool {
        self.state.is_some()
    }

    /// Build a child under this slot's current incarnation.
    ///
    /// # Panics
    /// Panics if the previous child has not been retired.
    pub fn mount<C: ViewPathTracker, R>(
        &mut self,
        ctx: &mut C,
        build: impl FnOnce(&mut C) -> (R, T),
    ) -> R {
        assert!(
            !self.is_mounted(),
            "Retire the mounted child before replacing it"
        );
        let (output, state) = ctx.with_id(self.generation.id(), build);
        self.state = Some(state);
        output
    }

    /// Update the mounted child under its scoped path, returning whether it exists.
    pub fn update<C: ViewPathTracker>(
        &mut self,
        ctx: &mut C,
        update: impl FnOnce(&mut C, &mut T),
    ) -> bool {
        let Some(state) = self.state.as_mut() else {
            return false;
        };
        ctx.with_id(self.generation.id(), |ctx| update(ctx, state));
        true
    }

    /// Retire the child and run teardown under its original path, if mounted.
    ///
    /// Invalidate the generation before invoking user code so a panicking
    /// teardown cannot accidentally revive a route when the slot is reused.
    pub fn retire<C: ViewPathTracker>(
        &mut self,
        ctx: &mut C,
        teardown: impl FnOnce(&mut C, &mut T),
    ) {
        if let Some(mut state) = self.state.take() {
            let id = self.generation.id();
            self.generation.advance();
            ctx.with_id(id, |ctx| teardown(ctx, &mut state));
        }
    }

    /// Consume the next routing component and access the matching live child.
    pub fn route(&mut self, message: &mut crate::MessageCtx) -> Option<&mut T> {
        if self.generation.accept(message) {
            self.state.as_mut()
        } else {
            None
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DynMessage, MessageCtx, docs::Fake};

    #[test]
    fn optional_slot_scopes_mount_update_retirement_and_rejects_retired_messages() {
        let mut slot = OptionalRoute::empty();
        let mut ctx = Fake::default();
        let old_path = slot.mount(&mut ctx, |ctx| (ctx.view_path().to_vec(), 1_u32));
        assert!(ctx.view_path().is_empty(), "mount restores parent path");
        assert!(slot.update(&mut ctx, |ctx, state| {
            assert_eq!(ctx.view_path(), old_path.as_slice());
            *state += 1;
        }));
        let message = |path| MessageCtx::new(Environment::default(), path, DynMessage::new(()));
        assert_eq!(slot.route(&mut message(old_path.clone())).copied(), Some(2));
        slot.retire(&mut ctx, |ctx, state| {
            assert_eq!(
                ctx.view_path(),
                old_path.as_slice(),
                "teardown uses old path"
            );
            assert_eq!(*state, 2, "teardown receives current state");
        });
        assert!(
            ctx.view_path().is_empty(),
            "retirement restores parent path"
        );
        assert!(!slot.is_mounted());
        assert!(slot.route(&mut message(old_path.clone())).is_none());
        let next_path = slot.mount(&mut ctx, |ctx| (ctx.view_path().to_vec(), 3));
        assert_ne!(
            old_path, next_path,
            "recreated child must get a new identity"
        );
        assert!(slot.route(&mut message(old_path)).is_none());
        assert_eq!(slot.route(&mut message(next_path)).copied(), Some(3));
    }
}
