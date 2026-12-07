// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Statically typed alternatives to the type-erased [`AnyWidgetView`](`crate::any_view::AnyWidgetView`).

use yarugc_widgets::accesskit::{Node, Role};
use yarugc_widgets::core::{
    AccessCtx, ChildrenIds, FromDynWidget, LayoutCtx, MeasureCtx, NoAction, PaintCtx,
    PropertiesRef, RegisterCtx, Widget, WidgetPod,
};
use yarugc_widgets::imaging::Painter;
use yarugc_widgets::kurbo::{Axis, Point, Size};
use yarugc_widgets::layout::{LenReq, Length};

use crate::core::Mut;
use crate::core::one_of::OneOf;
use crate::{Pod, ViewCtx};

macro_rules! one_of_downcasts {
    ($(($method:ident, $variant:ident)),* $(,)?) => {
        $(
            fn $method<R>(
                elem: &mut Mut<'_, Self::OneOfElement>,
                f: impl FnOnce(Mut<'_, Pod<$variant>>) -> R,
            ) -> Option<R> {
                match elem.widget {
                    OneOfWidget::$variant(child) => elem.ctx.get_mut(child.id()).map(f),
                    _ => None,
                }
            }
        )*
    };
}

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
    type OneOfElement = Pod<OneOfWidget<A, B, C, D, E, F, G, H, I>>;

    one_of_downcasts!(
        (with_downcast_a, A),
        (with_downcast_b, B),
        (with_downcast_c, C),
        (with_downcast_d, D),
        (with_downcast_e, E),
        (with_downcast_f, F),
        (with_downcast_g, G),
        (with_downcast_h, H),
        (with_downcast_i, I),
    );
    fn upcast_one_of_element(
        &mut self,
        elem: OneOf<Pod<A>, Pod<B>, Pod<C>, Pod<D>, Pod<E>, Pod<F>, Pod<G>, Pod<H>, Pod<I>>,
    ) -> Self::OneOfElement {
        match elem {
            OneOf::A(w) => Pod::new(OneOfWidget::A(w.new_widget.into_pod())),
            OneOf::B(w) => Pod::new(OneOfWidget::B(w.new_widget.into_pod())),
            OneOf::C(w) => Pod::new(OneOfWidget::C(w.new_widget.into_pod())),
            OneOf::D(w) => Pod::new(OneOfWidget::D(w.new_widget.into_pod())),
            OneOf::E(w) => Pod::new(OneOfWidget::E(w.new_widget.into_pod())),
            OneOf::F(w) => Pod::new(OneOfWidget::F(w.new_widget.into_pod())),
            OneOf::G(w) => Pod::new(OneOfWidget::G(w.new_widget.into_pod())),
            OneOf::H(w) => Pod::new(OneOfWidget::H(w.new_widget.into_pod())),
            OneOf::I(w) => Pod::new(OneOfWidget::I(w.new_widget.into_pod())),
        }
    }

    fn update_one_of_element_mut(
        elem_mut: &mut Mut<'_, Self::OneOfElement>,
        new_elem: OneOf<Pod<A>, Pod<B>, Pod<C>, Pod<D>, Pod<E>, Pod<F>, Pod<G>, Pod<H>, Pod<I>>,
    ) {
        let new_inner = match new_elem {
            OneOf::A(w) => OneOfWidget::A(w.new_widget.into_pod()),
            OneOf::B(w) => OneOfWidget::B(w.new_widget.into_pod()),
            OneOf::C(w) => OneOfWidget::C(w.new_widget.into_pod()),
            OneOf::D(w) => OneOfWidget::D(w.new_widget.into_pod()),
            OneOf::E(w) => OneOfWidget::E(w.new_widget.into_pod()),
            OneOf::F(w) => OneOfWidget::F(w.new_widget.into_pod()),
            OneOf::G(w) => OneOfWidget::G(w.new_widget.into_pod()),
            OneOf::H(w) => OneOfWidget::H(w.new_widget.into_pod()),
            OneOf::I(w) => OneOfWidget::I(w.new_widget.into_pod()),
        };
        let old_inner = std::mem::replace(elem_mut.widget, new_inner);
        match old_inner {
            OneOfWidget::A(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::B(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::C(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::D(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::E(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::F(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::G(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::H(w) => elem_mut.ctx.remove_child(w),
            OneOfWidget::I(w) => elem_mut.ctx.remove_child(w),
        }
    }
}

impl crate::core::one_of::PhantomElementCtx for ViewCtx {
    type PhantomElement = Pod<dyn Widget>;
}

/// Widget element used by the statically typed alternatives in [`yarugc_view_core::one_of`].
pub enum OneOfWidget<
    A: Widget + ?Sized,
    B: Widget + ?Sized,
    C: Widget + ?Sized,
    D: Widget + ?Sized,
    E: Widget + ?Sized,
    F: Widget + ?Sized,
    G: Widget + ?Sized,
    H: Widget + ?Sized,
    I: Widget + ?Sized,
> {
    /// The active widget for alternative `A`.
    A(WidgetPod<A>),
    /// The active widget for alternative `B`.
    B(WidgetPod<B>),
    /// The active widget for alternative `C`.
    C(WidgetPod<C>),
    /// The active widget for alternative `D`.
    D(WidgetPod<D>),
    /// The active widget for alternative `E`.
    E(WidgetPod<E>),
    /// The active widget for alternative `F`.
    F(WidgetPod<F>),
    /// The active widget for alternative `G`.
    G(WidgetPod<G>),
    /// The active widget for alternative `H`.
    H(WidgetPod<H>),
    /// The active widget for alternative `I`.
    I(WidgetPod<I>),
}

impl<
    A: Widget + ?Sized,
    B: Widget + ?Sized,
    C: Widget + ?Sized,
    D: Widget + ?Sized,
    E: Widget + ?Sized,
    F: Widget + ?Sized,
    G: Widget + ?Sized,
    H: Widget + ?Sized,
    I: Widget + ?Sized,
> std::fmt::Debug for OneOfWidget<A, B, C, D, E, F, G, H, I>
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::A(child) => f.debug_tuple("A").field(child).finish(),
            Self::B(child) => f.debug_tuple("B").field(child).finish(),
            Self::C(child) => f.debug_tuple("C").field(child).finish(),
            Self::D(child) => f.debug_tuple("D").field(child).finish(),
            Self::E(child) => f.debug_tuple("E").field(child).finish(),
            Self::F(child) => f.debug_tuple("F").field(child).finish(),
            Self::G(child) => f.debug_tuple("G").field(child).finish(),
            Self::H(child) => f.debug_tuple("H").field(child).finish(),
            Self::I(child) => f.debug_tuple("I").field(child).finish(),
        }
    }
}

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
> Widget for OneOfWidget<A, B, C, D, E, F, G, H, I>
{
    type Action = NoAction;

    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        match self {
            Self::A(w) => ctx.register_child(w),
            Self::B(w) => ctx.register_child(w),
            Self::C(w) => ctx.register_child(w),
            Self::D(w) => ctx.register_child(w),
            Self::E(w) => ctx.register_child(w),
            Self::F(w) => ctx.register_child(w),
            Self::G(w) => ctx.register_child(w),
            Self::H(w) => ctx.register_child(w),
            Self::I(w) => ctx.register_child(w),
        }
    }

    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        _props: &PropertiesRef<'_>,
        axis: Axis,
        _len_req: LenReq,
        cross_length: Option<Length>,
    ) -> Length {
        match self {
            Self::A(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::B(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::C(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::D(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::E(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::F(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::G(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::H(w) => ctx.redirect_measurement(w, axis, cross_length),
            Self::I(w) => ctx.redirect_measurement(w, axis, cross_length),
        }
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _props: &PropertiesRef<'_>, size: Size) {
        match self {
            Self::A(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::B(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::C(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::D(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::E(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::F(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::G(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::H(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
            Self::I(w) => {
                ctx.run_layout(w, size);
                ctx.place_child(w, Point::ORIGIN);
            }
        }
    }

    fn paint(
        &mut self,
        _ctx: &mut PaintCtx<'_>,
        _props: &PropertiesRef<'_>,
        _painter: &mut Painter<'_>,
    ) {
    }

    fn accessibility_role(&self) -> Role {
        Role::GenericContainer
    }

    fn accessibility(
        &mut self,
        _ctx: &mut AccessCtx<'_>,
        _props: &PropertiesRef<'_>,
        _node: &mut Node,
    ) {
    }

    fn children_ids(&self) -> ChildrenIds {
        match self {
            Self::A(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::B(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::C(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::D(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::E(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::F(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::G(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::H(w) => ChildrenIds::from_slice(&[w.id()]),
            Self::I(w) => ChildrenIds::from_slice(&[w.id()]),
        }
    }
}
