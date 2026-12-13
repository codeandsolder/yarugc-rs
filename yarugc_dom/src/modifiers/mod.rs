// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! This module contains DOM element modifiers, e.g. to add attributes/classes/styles.
//!
//! A modifier is usually a part/attribute of a [`ViewElement`](crate::core::ViewElement),
//! and has corresponding Views, usually meant to be used in a builder-style.
//!
//! One such example is setting attributes on a DOM element, like this:
//! ```
//! use yarugc_dom::{interfaces::Element, elements::html::{a, canvas, input}};
//! // ...
//! # use yarugc_dom::elements::html::div;
//! # fn component() -> impl Element<()> {
//! # div((
//! a("a link to an anchor").attr("href", "#anchor"),
//! // attribute will only appear if condition is met
//! // previous attribute is overwritten (and removed if condition is false)
//! a("a link to a new anchor - *maybe*")
//!     .attr("href", "#anchor")
//!     .attr("href", true.then_some("#new-anchor")),
//! input(()).attr("autofocus", true),
//! canvas(()).attr("width", 300)
//! # ))
//! # }
//! ```
//!
//! These modifiers have to fulfill some properties to be able to be used without unwanted side-effects.
//! As the modifier-views are usually depending on a bound on its `View::Element`, the following needs to be supported:
//!
//! ```
//! use yarugc_dom::{
//!     core::{frozen, one_of::Either},
//!     interfaces::Element,
//!     elements::html::{div, span},
//!     modifiers::style as s,
//! };
//! // ...
//! # fn component() -> impl Element<()> {
//! # div((
//! // Memoized views may never update their memoized modifiers:
//! frozen(|| div("this will be created only once").class("shadow"))
//!     .class(["text-center", "flex"]),
//! // For some cases be able to read possibly memoized modifiers.
//! // Following results in the style attribute:
//! // `transform: translate(10px, 10px) scale(2.0)` and is updated, when `.scale` changes
//! frozen(|| div("transformed").style(s("transform", "translate(10px, 10px)")))
//!     .scale(2.0),
//! // OneOf/Either views can change their underlying element type, while supporting the same modifier:
//! (if true { Either::A(div("div").class("w-full")) } else { Either::B(span("span")) })
//!     .class("text-center")
//! # ))
//! # }
//! ```
//!
//! They should also aim to produce as little DOM traffic (i.e. js calls to modify the DOM-tree) as possible to be efficient.
mod attribute;
pub use attribute::*;

mod form_value;
pub use form_value::{FormValue, FormValueState};

mod class;
pub use class::*;

mod style;
pub use style::*;

mod overwrite;
pub use overwrite::*;

mod elements;
pub use elements::*;

use crate::{AnyPod, DomNode, Pod, PodFlags, PodMut};

/// A named DOM property that is either set to a value or removed.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum NamedModifier<V> {
    /// Set the property.
    Set(std::borrow::Cow<'static, str>, V),
    /// Remove the property.
    Remove(std::borrow::Cow<'static, str>),
}

impl<V> NamedModifier<V> {
    /// The property name.
    #[must_use = "Use the name to identify the property."]
    pub const fn name(&self) -> &std::borrow::Cow<'static, str> {
        let (Self::Set(name, _) | Self::Remove(name)) = self;
        name
    }

    /// Consume the modifier and return its property name.
    #[must_use = "Use the name to identify the property."]
    pub fn into_name(self) -> std::borrow::Cow<'static, str> {
        let (Self::Set(name, _) | Self::Remove(name)) = self;
        name
    }
}

/// Retained ordered modifications and dirty names, shared by attributes and styles.
/// The application of those modifications remains specific to their DOM semantics.
struct NamedModifierState<V> {
    modifiers: Vec<NamedModifier<V>>,
    updated: crate::vecmap::VecMap<std::borrow::Cow<'static, str>, ()>,
    idx: usize,
}

impl<V> Default for NamedModifierState<V> {
    fn default() -> Self {
        Self::new(0)
    }
}

impl<V> std::fmt::Debug for NamedModifierState<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NamedModifierState")
            .field("modifier_count", &self.modifiers.len())
            .field("dirty_count", &self.updated.len())
            .field("idx", &self.idx)
            .finish_non_exhaustive()
    }
}

impl<V> NamedModifierState<V> {
    fn new(size_hint: usize) -> Self {
        Self {
            modifiers: Vec::with_capacity(size_hint),
            updated: crate::vecmap::VecMap::default(),
            idx: 0,
        }
    }

    fn push(&mut self, flags: &mut PodFlags, modifier: NamedModifier<V>) {
        debug_assert!(flags.was_created(), "push requires a newly created element");
        flags.set_needs_update();
        self.modifiers.push(modifier);
        self.idx += 1;
    }

    fn insert(&mut self, flags: &mut PodFlags, modifier: NamedModifier<V>) {
        debug_assert!(!flags.was_created(), "insert requires an existing element");
        self.updated.insert(modifier.name().clone(), ());
        flags.set_needs_update();
        self.modifiers.insert(self.idx, modifier);
        self.idx += 1;
    }

    fn mutate<R>(&mut self, flags: &mut PodFlags, f: impl FnOnce(&mut NamedModifier<V>) -> R) -> R {
        debug_assert!(!flags.was_created(), "mutate requires an existing element");
        let modifier = &mut self.modifiers[self.idx];
        let old = modifier.name().clone();
        let result = f(modifier);
        let new = modifier.name();
        if *new != old {
            self.updated.insert(new.clone(), ());
        }
        flags.set_needs_update();
        self.updated.insert(old, ());
        self.idx += 1;
        result
    }

    fn update(
        &mut self,
        flags: &mut PodFlags,
        changed: impl FnOnce() -> bool,
        next: impl FnOnce() -> NamedModifier<V>,
    ) {
        if flags.was_created() {
            self.push(flags, next());
        } else if changed() {
            self.mutate(flags, |modifier| *modifier = next());
        } else {
            self.skip(flags, 1);
        }
    }

    fn skip(&mut self, flags: &PodFlags, count: usize) {
        debug_assert!(!flags.was_created(), "skip requires an existing element");
        self.idx += count;
    }

    fn delete(&mut self, flags: &mut PodFlags, count: usize) {
        debug_assert!(!flags.was_created(), "delete requires an existing element");
        flags.set_needs_update();
        for modifier in self.modifiers.drain(self.idx..self.idx + count) {
            self.updated.insert(modifier.into_name(), ());
        }
    }
}

/// This struct is a container, with the current Element state (e.g. whether it was created/hydrated or generally needs an update), and the modifier itself.
#[derive(Debug)]
pub struct Modifier<'a, M> {
    /// The retained modifier state being reconciled.
    pub modifier: &'a mut M,
    /// Shared node lifecycle and update flags.
    pub flags: &'a mut PodFlags,
}

impl<'a, M> Modifier<'a, M> {
    /// Pair a retained modifier with its owning node flags.
    pub const fn new(modifier: &'a mut M, flags: &'a mut PodFlags) -> Self {
        Self { modifier, flags }
    }
}

/// This trait is intended to give access to modifiers of a [`ViewElement`](crate::core::ViewElement).
pub trait WithModifier<M> {
    /// Borrow the requested modifier and the flags for its owning node.
    fn modifier(&mut self) -> Modifier<'_, M>;
}

impl<T, N: DomNode<Props: AsMut<T>>> WithModifier<T> for Pod<N> {
    fn modifier(&mut self) -> Modifier<'_, T> {
        Modifier::new(
            <N::Props as AsMut<T>>::as_mut(&mut self.props),
            &mut self.flags,
        )
    }
}

impl<T, N: DomNode<Props: AsMut<T>>> WithModifier<T> for PodMut<'_, N> {
    fn modifier(&mut self) -> Modifier<'_, T> {
        Modifier::new(<N::Props as AsMut<T>>::as_mut(self.props), self.flags)
    }
}

/// Ordered retained children of a DOM element.
pub type Children = Vec<AnyPod>;

#[cfg(test)]
mod named_modifier_tests {
    use super::{NamedModifier, NamedModifierState, PodFlags};

    #[test]
    fn unchanged_property_does_not_convert_or_dirty_its_value() {
        let mut state = NamedModifierState::default();
        let mut flags = PodFlags::new(false);
        state.update(&mut flags, || false, || NamedModifier::Set("a".into(), 1));
        assert_eq!(state.modifiers, [NamedModifier::Set("a".into(), 1)]);
        flags.clear();
        state.idx = 0;
        state.update(
            &mut flags,
            || false,
            || panic!("unchanged property was converted"),
        );
        assert!(!flags.needs_update());
        assert!(state.updated.is_empty());
        assert_eq!(state.idx, 1);
        state.idx = 0;
        state.update(&mut flags, || true, || NamedModifier::Remove("a".into()));
        assert!(flags.needs_update());
        assert_eq!(state.modifiers, [NamedModifier::Remove("a".into())]);
        assert!(state.updated.contains_key("a"));
    }

    #[test]
    fn edits_track_both_renamed_and_deleted_properties() {
        let mut state = NamedModifierState::default();
        let mut flags = PodFlags::new(false);
        state.push(&mut flags, NamedModifier::Set("a".into(), 1));
        state.push(&mut flags, NamedModifier::Set("b".into(), 2));
        assert_eq!(state.idx, 2, "initial push advances the cursor");
        flags.clear();
        state.idx = 0;
        state.mutate(&mut flags, |entry| {
            *entry = NamedModifier::Set("c".into(), 3);
        });
        state.delete(&mut flags, 1);
        state.insert(&mut flags, NamedModifier::Set("d".into(), 4));
        assert_eq!(
            state.idx, 2,
            "reconciliation advances past both retained entries"
        );
        assert_eq!(
            state.modifiers,
            [
                NamedModifier::Set("c".into(), 3),
                NamedModifier::Set("d".into(), 4)
            ],
            "retain ordered edits"
        );
        assert_eq!(
            state.updated.keys().map(AsRef::as_ref).collect::<Vec<_>>(),
            ["a", "b", "c", "d"],
            "mark old and new names for reconciliation"
        );
        assert!(
            flags.needs_update(),
            "edited modifiers must request a DOM update"
        );
    }
}
