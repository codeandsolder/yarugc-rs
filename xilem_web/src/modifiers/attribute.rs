// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::marker::PhantomData;

use wasm_bindgen::{JsCast, UnwrapThrowExt};

use crate::core::{Mut, View, ViewElement, ViewMarker};
use crate::modifiers::{Modifier, WithModifier};
use crate::{AttributeValue, DomView, IntoAttributeValue, ViewCtx};

type CowStr = std::borrow::Cow<'static, str>;

/// A modifier that sets or removes a named attribute property.
pub type AttributeModifier = super::NamedModifier<AttributeValue>;

impl<K: Into<CowStr>, V: IntoAttributeValue> From<(K, V)> for AttributeModifier {
    fn from((name, value): (K, V)) -> Self {
        match value.into_attr_value() {
            Some(value) => Self::Set(name.into(), value),
            None => Self::Remove(name.into()),
        }
    }
}

/// Retained modifiers for the attributes of an element.
#[derive(Default, Debug)]
pub struct Attributes(super::NamedModifierState<AttributeValue>);

impl Attributes {
    /// Creates a new `Attributes` modifier.
    ///
    /// `size_hint` is used to avoid unnecessary allocations while traversing up the view-tree when adding modifiers in [`View::build`].
    pub(crate) fn new(size_hint: usize) -> Self {
        Self(super::NamedModifierState::new(size_hint))
    }

    /// Applies potential changes of the attributes of an element to the underlying DOM node.
    pub fn apply_changes(this: Modifier<'_, Self>, element: &web_sys::Element) {
        let Modifier { modifier, flags } = this;

        if !flags.in_hydration() && flags.was_created() {
            for modifier in &modifier.0.modifiers {
                match modifier {
                    AttributeModifier::Remove(n) => remove_attribute(element, n),
                    AttributeModifier::Set(n, v) => set_attribute(element, n, &v.serialize()),
                }
            }
        } else if !modifier.0.updated.is_empty() {
            for m in modifier.0.modifiers.iter().rev() {
                match m {
                    AttributeModifier::Remove(name)
                        if modifier.0.updated.remove(name).is_some() =>
                    {
                        remove_attribute(element, name);
                    }
                    AttributeModifier::Set(name, value)
                        if modifier.0.updated.remove(name).is_some() =>
                    {
                        set_attribute(element, name, &value.serialize());
                    }
                    _ => {}
                }
            }
            // if there's any remaining key in updated, it means these are deleted keys
            for (name, ()) in modifier.0.updated.drain() {
                remove_attribute(element, &name);
            }
        }
        debug_assert!(
            modifier.0.updated.is_empty(),
            "attribute reconciliation must consume every dirty key"
        );
    }

    #[inline]
    /// Rebuilds the current element, while ensuring that the order of the modifiers stays correct.
    /// Any children should be rebuilt in inside `f`, *before* modifying any other properties of [`Attributes`].
    pub fn rebuild<E: WithModifier<Self>>(mut element: E, prev_len: usize, f: impl FnOnce(E)) {
        element.modifier().modifier.0.idx -= prev_len;
        f(element);
    }

    #[inline]
    /// Pushes `modifier` at the end of the current modifiers.
    ///
    /// Must only be used when `this.flags.was_created() == true`.
    pub fn push(this: &mut Modifier<'_, Self>, modifier: impl Into<AttributeModifier>) {
        this.modifier.0.push(this.flags, modifier.into());
    }

    #[inline]
    /// Inserts `modifier` at the current index.
    ///
    /// Must only be used when `this.flags.was_created() == false`.
    pub fn insert(this: &mut Modifier<'_, Self>, modifier: impl Into<AttributeModifier>) {
        this.modifier.0.insert(this.flags, modifier.into());
    }

    #[inline]
    /// Mutates the next modifier.
    ///
    /// Must only be used when `this.flags.was_created() == false`.
    pub fn mutate<R>(
        this: &mut Modifier<'_, Self>,
        f: impl FnOnce(&mut AttributeModifier) -> R,
    ) -> R {
        this.modifier.0.mutate(this.flags, f)
    }

    /// Skips the next `count` modifiers.
    ///
    /// Must only be used when `this.flags.was_created() == false`.
    pub fn skip(this: &mut Modifier<'_, Self>, count: usize) {
        this.modifier.0.skip(this.flags, count);
    }

    /// Deletes the next `count` modifiers.
    ///
    /// Must only be used when `this.flags.was_created() == false`.
    pub fn delete(this: &mut Modifier<'_, Self>, count: usize) {
        this.modifier.0.delete(this.flags, count);
    }

    /// Updates the next modifier, based on the diff of `prev` and `next`.
    pub fn update(
        this: &mut Modifier<'_, Self>,
        prev: &AttributeModifier,
        next: &AttributeModifier,
    ) {
        if this.flags.was_created() {
            Self::push(this, next.clone());
        } else if next != prev {
            Self::mutate(this, |modifier| *modifier = next.clone());
        } else {
            Self::skip(this, 1);
        }
    }

    /// Updates the next modifier, based on the diff of `prev` and `next`, this can be used only when the previous modifier has the same name `key`, and only its value has changed.
    pub fn update_with_same_key<Value: IntoAttributeValue + PartialEq + Clone>(
        this: &mut Modifier<'_, Self>,
        key: impl Into<CowStr>,
        prev: &Value,
        next: &Value,
    ) {
        if this.flags.was_created() {
            Self::push(this, (key, next.clone()));
        } else if next != prev {
            Self::mutate(this, |modifier| *modifier = (key, next.clone()).into());
        } else {
            Self::skip(this, 1);
        }
    }
}

fn html_input_attr_assertions(element: &web_sys::Element, name: &str) {
    debug_assert!(
        !(element.is_instance_of::<web_sys::HtmlInputElement>() && name == "checked"),
        "Using `checked` as attribute on a checkbox is not supported, \
         use the `el.checked()` or `el.default_checked()` modifier instead."
    );
    debug_assert!(
        !(element.is_instance_of::<web_sys::HtmlInputElement>() && name == "disabled"),
        "Using `disabled` as attribute on an input element is not supported, \
         use the `el.disabled()` modifier instead."
    );
}

fn element_attr_assertions(element: &web_sys::Element, name: &str) {
    debug_assert_ne!(
        name, "class",
        "Using `class` as attribute is not supported, use the `el.class()` modifier instead"
    );
    debug_assert_ne!(
        name, "style",
        "Using `style` as attribute is not supported, use the `el.style()` modifier instead"
    );
    html_input_attr_assertions(element, name);
}

fn set_attribute(element: &web_sys::Element, name: &str, value: &str) {
    element_attr_assertions(element, name);

    element.set_attribute(name, value).unwrap_throw();
}

fn remove_attribute(element: &web_sys::Element, name: &str) {
    element_attr_assertions(element, name);
    element.remove_attribute(name).unwrap_throw();
}

/// A view to add an attribute to [`Element`](`crate::interfaces::Element`) derived components.
///
/// See [`Element::attr`](`crate::interfaces::Element::attr`) for more usage information.
pub struct Attr<V, State, Action> {
    inner: V,
    modifier: AttributeModifier,
    phantom: PhantomData<fn() -> (State, Action)>,
}

impl<V, State, Action> std::fmt::Debug for Attr<V, State, Action> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attr")
            .field("inner_type", &std::any::type_name::<V>())
            .field("name", &self.modifier.name())
            .finish_non_exhaustive()
    }
}

impl<V, State, Action> Attr<V, State, Action> {
    /// Create an [`Attr`] view. When `value` is `None`, it means remove the `name` attribute.
    ///
    /// Usually [`Element::attr`](`crate::interfaces::Element::attr`) should be used instead of this function.
    pub fn new(el: V, name: CowStr, value: Option<AttributeValue>) -> Self {
        let modifier = match value {
            Some(value) => AttributeModifier::Set(name, value),
            None => AttributeModifier::Remove(name),
        };
        Self {
            inner: el,
            modifier,
            phantom: PhantomData,
        }
    }
}

impl<V, State, Action> ViewMarker for Attr<V, State, Action> {}
impl<V, State, Action> View<State, Action, ViewCtx> for Attr<V, State, Action>
where
    State: 'static,
    Action: 'static,
    V: DomView<State, Action, Element: WithModifier<Attributes>>,
    for<'a> <V::Element as ViewElement>::Mut<'a>: WithModifier<Attributes>,
{
    type Element = V::Element;

    type ViewState = V::ViewState;

    fn build(&self, ctx: &mut ViewCtx, app_state: &mut State) -> (Self::Element, Self::ViewState) {
        let (mut element, state) =
            ctx.with_size_hint::<Attributes, _>(1, |ctx| self.inner.build(ctx, app_state));
        Attributes::push(&mut element.modifier(), self.modifier.clone());
        (element, state)
    }

    fn rebuild(
        &self,
        prev: &Self,
        view_state: &mut Self::ViewState,
        ctx: &mut ViewCtx,
        element: Mut<'_, Self::Element>,
        app_state: &mut State,
    ) {
        Attributes::rebuild(element, 1, |mut element| {
            self.inner.rebuild(
                &prev.inner,
                view_state,
                ctx,
                element.reborrow_mut(),
                app_state,
            );
            Attributes::update(&mut element.modifier(), &prev.modifier, &self.modifier);
        });
    }

    forward_view_lifecycle!(inner, State, Action);
}
