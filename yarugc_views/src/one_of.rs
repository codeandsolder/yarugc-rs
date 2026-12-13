// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Typed alternatives use the same single-child host as type-erased views.

use yarugc_widgets::core::{FromDynWidget, NewWidget, Widget};
use yarugc_widgets::widgets::Passthrough;

use crate::core::Mut;
use crate::core::one_of::OneOf;
use crate::{Pod, ViewCtx};

/// Native widget host for a typed alternative.
///
/// The metadata is the zero-based variant index, independent of the child's
/// concrete widget type. The host therefore remains the same type and size
/// for all alternatives, while retaining checked variant downcasts.
pub type OneOfWidget = Passthrough<u8>;

// Keep the mapping from alternatives to slot indices in one place.
macro_rules! alternatives {
    ($callback:ident) => {
        $callback!(
            (with_downcast_a, A, 0),
            (with_downcast_b, B, 1),
            (with_downcast_c, C, 2),
            (with_downcast_d, D, 3),
            (with_downcast_e, E, 4),
            (with_downcast_f, F, 5),
            (with_downcast_g, G, 6),
            (with_downcast_h, H, 7),
            (with_downcast_i, I, 8),
        );
    };
}

macro_rules! one_of_downcasts {
    ($(($method:ident, $variant:ident, $index:literal)),* $(,)?) => {
        $(
            fn $method<R>(
                elem: &mut Mut<'_, Self::OneOfElement>,
                f: impl FnOnce(Mut<'_, Pod<$variant>>) -> R,
            ) -> Option<R> {
                if *elem.widget.data() != $index {
                    return None;
                }
                Passthrough::child_mut(elem).map(f)
            }
        )*
    };
}

type PodAlternatives<A, B, C, D, E, F, G, H, I> =
    OneOf<Pod<A>, Pod<B>, Pod<C>, Pod<D>, Pod<E>, Pod<F>, Pod<G>, Pod<H>, Pod<I>>;

macro_rules! erase_alternative {
    ($(($method:ident, $variant:ident, $index:literal)),* $(,)?) => {
        fn erase<
            $($variant: Widget + FromDynWidget + ?Sized),*
        >(elem: PodAlternatives<$($variant),*>) -> (NewWidget<dyn Widget>, u8) {
            match elem {
                $(OneOf::$variant(child) => (child.new_widget.erased(), $index)),*
            }
        }
    };
}

alternatives!(erase_alternative);

impl<
    A: Widget + FromDynWidget + ?Sized,
    B: Widget + FromDynWidget + ?Sized,
    C: Widget + FromDynWidget + ?Sized,
    D: Widget + FromDynWidget + ?Sized,
    E: Widget + FromDynWidget + ?Sized,
    F: Widget + FromDynWidget + ?Sized,
    G: Widget + FromDynWidget + ?Sized,
    H: Widget + FromDynWidget + ?Sized,
    I: Widget + FromDynWidget + ?Sized,
>
    crate::core::one_of::OneOfCtx<
        Pod<A>,
        Pod<B>,
        Pod<C>,
        Pod<D>,
        Pod<E>,
        Pod<F>,
        Pod<G>,
        Pod<H>,
        Pod<I>,
    > for ViewCtx
{
    type OneOfElement = Pod<OneOfWidget>;

    alternatives!(one_of_downcasts);

    fn upcast_one_of_element(
        &mut self,
        elem: PodAlternatives<A, B, C, D, E, F, G, H, I>,
    ) -> Self::OneOfElement {
        let (child, variant) = erase(elem);
        Pod::new(Passthrough::with_data(child, variant))
    }

    fn update_one_of_element_mut(
        elem: &mut Mut<'_, Self::OneOfElement>,
        new_elem: PodAlternatives<A, B, C, D, E, F, G, H, I>,
    ) {
        let (child, variant) = erase(new_elem);
        Passthrough::replace(elem, child, variant);
    }
}

impl crate::core::one_of::PhantomElementCtx for ViewCtx {
    type PhantomElement = Pod<dyn Widget>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{View, one_of::Either};
    use crate::test_support::{render_root, view_context};
    use crate::view::{Label, label};

    #[test]
    fn typed_alternatives_with_identical_widget_types_replace_on_variant_change() {
        let mut ctx = view_context();
        let a: Either<Label, Label> = Either::A(label("first"));
        let next: Either<Label, Label> = Either::A(label("updated"));
        let b: Either<Label, Label> = Either::B(label("second"));
        let (pod, mut state) = View::<(), (), ViewCtx>::build(&a, &mut ctx, &mut ());
        let (mut root, _receiver) = render_root(pod.new_widget, (100, 100));
        let original = root.get_layer_root(0).unwrap().children()[0].id();

        root.edit_base_layer(|element| {
            View::<(), (), ViewCtx>::rebuild(&next, &a, &mut state, &mut ctx, element, &mut ());
        })
        .unwrap();
        assert_eq!(
            root.get_layer_root(0).unwrap().children()[0].id(),
            original,
            "same alternative must retain its widget"
        );
        root.edit_base_layer(|element| {
            View::<(), (), ViewCtx>::rebuild(&b, &next, &mut state, &mut ctx, element, &mut ());
        })
        .unwrap();
        let host = root.get_layer_root(0).unwrap();
        let child = host.children()[0];
        assert_ne!(
            child.id(),
            original,
            "variant change must replace even identical widget types"
        );
        assert!(
            root.get_widget(original).is_none(),
            "retired child must leave the tree"
        );
        assert_eq!(
            child
                .downcast::<yarugc_widgets::widgets::Label>()
                .unwrap()
                .text()
                .to_string(),
            "second",
            "replacement has the new variant's content"
        );
    }
}
