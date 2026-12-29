// Copyright 2025 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use std::sync::mpsc;

use yarugc_ui_testing::{ModularWidget, TestHarness};

use crate::core::{NewWidget, Widget, WidgetTag};
use crate::theme::test_property_set;
use crate::widgets::SizedBox;

#[test]
fn mutate_order() {
    let parent_tag = WidgetTag::named("parent");
    let child = NewWidget::new(SizedBox::empty());
    let parent = NewWidget::new(ModularWidget::new_parent(child)).with_tag(parent_tag);
    let grandparent = NewWidget::new(ModularWidget::new_parent(parent));

    let (sender, receiver) = mpsc::channel::<u32>();
    let sender1 = sender.clone();
    let sender2 = sender.clone();
    let sender3 = sender;

    let mut harness = TestHarness::create(test_property_set(), grandparent);
    harness
        .edit_widget(parent_tag, move |mut parent| {
            parent.ctx.mutate_self_later::<dyn Widget>(move |_| {
                sender2.send(2).unwrap();
            });

            parent
                .ctx
                .mutate_child_later(&parent.widget.state, move |_| {
                    sender3.send(3).unwrap();
                });

            sender1.send(1).unwrap();
        })
        .unwrap();

    let values: Vec<_> = receiver.iter().collect();
    assert_eq!(values, [1, 2, 3]);
}

#[test]
fn cancel_mutate() {
    let parent_tag = WidgetTag::named("parent");
    let child = NewWidget::new(SizedBox::empty());
    let parent = NewWidget::new(SizedBox::new(child)).with_tag(parent_tag);

    let mut harness = TestHarness::create(test_property_set(), parent);
    harness
        .edit_widget(parent_tag, move |mut parent| {
            {
                let mut child = SizedBox::child_mut::<dyn Widget>(&mut parent).unwrap();

                child.ctx.mutate_self_later::<dyn Widget>(move |_| {
                    panic!("This function should never get called");
                });
            }

            SizedBox::remove_child(&mut parent);
        })
        .unwrap();
}

#[test]
fn absent_or_mismatched_mutation_targets_do_not_run_callbacks() {
    use crate::core::WidgetMut;
    use crate::widgets::Label;

    let tag = WidgetTag::named("mutable-target");
    let missing_tag = WidgetTag::<SizedBox>::named("missing-target");
    let wrong_type = WidgetTag::<Label>::named("mutable-target");
    let child = NewWidget::new(SizedBox::empty()).with_tag(tag);
    let mut harness =
        TestHarness::create(test_property_set(), NewWidget::new(SizedBox::new(child)));
    let id = harness.get_widget(tag).unwrap().id();
    let root = harness.render_root();
    assert_eq!(
        root.edit_widget_with_tag(tag, |widget| widget.id()),
        Some(id)
    );
    assert!(
        root.edit_widget_with_tag(missing_tag, |_| panic!("missing tag"))
            .is_none()
    );
    assert!(
        root.edit_widget_with_tag(wrong_type, |_| panic!("wrong type"))
            .is_none()
    );
    assert!(
        root.edit_widget(id, |_: WidgetMut<'_, Label>| panic!("wrong widget type"))
            .is_none()
    );
    assert!(root.get_layer_root(usize::MAX).is_none());
    assert!(
        root.edit_layer(usize::MAX, |_: WidgetMut<'_, SizedBox>| panic!(
            "missing layer"
        ))
        .is_none()
    );

    let missing = NewWidget::new(SizedBox::empty()).id();
    let (send, recv) = mpsc::channel();
    harness
        .edit_root_widget(|mut root| {
            root.ctx
                .mutate_later::<Label>(id, |_| panic!("wrong deferred type"));
            root.ctx
                .mutate_later::<SizedBox>(missing, |_| panic!("absent deferred target"));
            root.ctx.mutate_later::<SizedBox>(id, move |widget| {
                send.send(widget.id()).unwrap();
            });
        })
        .unwrap();
    assert_eq!(recv.try_recv().unwrap(), id);

    harness
        .edit_root_widget(|mut root| SizedBox::remove_child(&mut root))
        .unwrap();
    assert!(
        harness
            .render_root()
            .edit_widget(id, |_: WidgetMut<'_, SizedBox>| panic!("removed widget"))
            .is_none()
    );
}

#[test]
fn typed_child_lookup_respects_registration_and_collection_slots() {
    use crate::core::CollectionWidget;
    use crate::layout::AsUnit;
    use crate::widgets::{Flex, Label};

    let label_tag = WidgetTag::named("old-label");
    let new_tag = WidgetTag::named("new-label");
    let parent = Flex::row()
        .with_fixed(NewWidget::new(Label::new("old")).with_tag(label_tag))
        .with_spacer(10.px())
        .prepare();
    let mut harness = TestHarness::create(test_property_set(), parent);
    let old_id = harness.get_widget(label_tag).unwrap().id();

    harness
        .edit_root_widget(|mut parent| {
            let root_id = parent.id();
            assert_eq!(Flex::get_mut::<Label>(&mut parent, 0).unwrap().id(), old_id);
            assert!(Flex::get_mut::<SizedBox>(&mut parent, 0).is_none());
            assert!(Flex::get_mut::<dyn Widget>(&mut parent, 1).is_none());
            assert!(Flex::get_mut::<dyn Widget>(&mut parent, usize::MAX).is_none());
            assert!(parent.ctx.get_mut::<Flex>(root_id).is_none());

            let replacement = NewWidget::new(Label::new("new")).with_tag(new_tag);
            let new_id = replacement.id();
            Flex::set(&mut parent, 0, replacement, 0.0).unwrap();
            assert!(parent.ctx.get_mut::<Label>(old_id).is_none());
            assert!(parent.ctx.get_mut::<Label>(new_id).is_none());
            assert!(Flex::get_mut::<Label>(&mut parent, 0).is_none());
        })
        .unwrap();

    let new_id = harness.get_widget(new_tag).unwrap().id();
    harness
        .edit_root_widget(|mut parent| {
            assert_eq!(Flex::get_mut::<Label>(&mut parent, 0).unwrap().id(), new_id);
            assert_eq!(
                parent.ctx.get_mut::<dyn Widget>(new_id).unwrap().id(),
                new_id
            );
            assert!(parent.ctx.get_mut::<Label>(old_id).is_none());
        })
        .unwrap();
}

#[test]
fn rejected_collection_mutations_leave_slots_and_widgets_intact() {
    use crate::core::{CollectionError, CollectionWidget};
    use crate::layout::AsUnit;
    use crate::widgets::{Flex, Label};

    let tag = WidgetTag::named("retained-child");
    let parent = Flex::row()
        .with_fixed(NewWidget::new(Label::new("original")).with_tag(tag))
        .with_spacer(17.px())
        .prepare();
    let mut harness = TestHarness::create(test_property_set(), parent);
    let original = harness.get_widget(tag).unwrap().id();
    let original_size = harness.root_widget().unwrap().ctx().border_box();
    harness
        .edit_root_widget(|mut parent| {
            let error = CollectionError::OutOfBounds { index: 3, len: 2 };
            assert_eq!(
                Flex::insert(&mut parent, 3, Label::new("invalid").prepare(), 0.),
                Err(error)
            );
            assert_eq!(
                Flex::set(&mut parent, 3, Label::new("invalid").prepare(), 0.),
                Err(error)
            );
            assert_eq!(Flex::remove(&mut parent, 3), Err(error));
            assert_eq!(Flex::swap(&mut parent, 0, 3), Err(error));
            assert_eq!(
                Flex::set_params(&mut parent, 1, 2.),
                Err(CollectionError::Spacer { index: 1 })
            );
            assert_eq!(Flex::set_spacer(&mut parent, 3, 1.px()), Err(error));
            assert_eq!(
                Flex::get_mut::<Label>(&mut parent, 0).unwrap().id(),
                original
            );
            assert_eq!(parent.widget.len(), 2);
        })
        .unwrap();
    assert_eq!(harness.get_widget(tag).unwrap().id(), original);
    assert_eq!(
        harness.root_widget().unwrap().ctx().border_box(),
        original_size
    );
}

#[test]
fn indexed_stack_insert_into_empty_and_swap_keep_a_valid_active_child() {
    use crate::core::{CollectionError, CollectionWidget};
    use crate::widgets::{IndexedStack, Label};

    let mut harness = TestHarness::create(test_property_set(), IndexedStack::new().prepare());
    harness
        .edit_root_widget(|mut stack| {
            IndexedStack::insert(&mut stack, 0, Label::new("first").prepare(), ()).unwrap();
            assert_eq!(stack.widget.active_child(), 0);
            IndexedStack::insert(&mut stack, 0, Label::new("second").prepare(), ()).unwrap();
            assert_eq!(stack.widget.active_child(), 1);
            assert_eq!(
                IndexedStack::set_active_child(&mut stack, 2),
                Err(CollectionError::OutOfBounds { index: 2, len: 2 })
            );
            assert_eq!(stack.widget.active_child(), 1);
            IndexedStack::swap(&mut stack, 0, 1).unwrap();
            assert_eq!(stack.widget.active_child(), 0);
            IndexedStack::remove(&mut stack, 0).unwrap();
            assert_eq!(stack.widget.active_child(), 0);
        })
        .unwrap();
}

fn assert_collection_tree<W, P>(harness: &TestHarness<W>, expected: &[crate::core::WidgetId])
where
    W: crate::core::CollectionWidget<P>,
{
    let root = harness.root_widget().unwrap();
    assert_eq!(
        root.children_ids().as_slice(),
        expected,
        "ordered child declarations"
    );
    assert_eq!(
        root.len(),
        expected.len(),
        "number of occupied widget slots"
    );
    for &id in expected {
        assert!(
            harness.get_widget_with_id(id).is_some(),
            "child {id:?} must be registered"
        );
    }
}

// Exercise the public mutation contract through actual registration and retirement,
// not the internal slot-storage implementation.
fn collection_lifecycle<W, P>(widget: W, params: P)
where
    W: crate::core::CollectionWidget<P>,
    P: Copy,
{
    use crate::core::CollectionError;
    use crate::widgets::Label;

    let mut harness = TestHarness::create(test_property_set(), widget.prepare());
    let a = Label::new("a").prepare();
    let b = Label::new("b").prepare();
    let c = Label::new("c").prepare();
    let replacement = Label::new("replacement").prepare();
    let transient = Label::new("transient").prepare();
    let [a_id, b_id, c_id, replacement_id, transient_id] =
        [a.id(), b.id(), c.id(), replacement.id(), transient.id()];
    harness
        .edit_root_widget(|mut root| {
            W::add(&mut root, a, params);
            W::add(&mut root, b, params);
            W::insert(&mut root, 1, c, params).unwrap();
            W::add(&mut root, transient, params);
            W::remove(&mut root, 3).unwrap();
            assert_eq!(
                root.widget.children_ids().as_slice(),
                [a_id, c_id, b_id],
                "slot order after insertion and pre-registration removal"
            );
        })
        .unwrap();

    assert_collection_tree::<W, P>(&harness, &[a_id, c_id, b_id]);
    assert!(
        harness.get_widget_with_id(transient_id).is_none(),
        "transient child must not register"
    );
    harness
        .edit_root_widget(|mut root| {
            let error = CollectionError::OutOfBounds { index: 4, len: 3 };
            assert_eq!(
                W::swap(&mut root, 0, 4),
                Err(error),
                "invalid swap must be atomic"
            );
            assert_eq!(W::remove(&mut root, 4), Err(error), "invalid removal");
            assert_eq!(
                W::insert(&mut root, 4, Label::new("invalid").prepare(), params),
                Err(error),
                "invalid insertion"
            );
            assert_eq!(
                W::set(&mut root, 4, Label::new("invalid").prepare(), params),
                Err(error),
                "invalid replacement"
            );
            assert_eq!(
                root.widget.children_ids().as_slice(),
                [a_id, c_id, b_id],
                "invalid mutations leave the order unchanged"
            );
            W::swap(&mut root, 1, 1).unwrap();
            W::swap(&mut root, 0, 2).unwrap();
            W::set(&mut root, 1, replacement, params).unwrap();
            assert!(
                root.ctx.get_mut::<Label>(c_id).is_none(),
                "replaced child retired immediately"
            );
            assert_eq!(
                W::get_mut::<Label>(&mut root, 0).unwrap().id(),
                b_id,
                "typed lookup follows reordered slot"
            );
        })
        .unwrap();
    assert_collection_tree::<W, P>(&harness, &[b_id, replacement_id, a_id]);
    assert!(
        harness.get_widget_with_id(c_id).is_none(),
        "replaced child must stay retired"
    );
    harness
        .edit_root_widget(|mut root| {
            W::remove(&mut root, 0).unwrap();
        })
        .unwrap();
    assert_collection_tree::<W, P>(&harness, &[replacement_id, a_id]);
    assert!(
        harness.get_widget_with_id(b_id).is_none(),
        "removed child must stay retired"
    );
    harness
        .edit_root_widget(|mut root| {
            W::clear(&mut root);
            W::clear(&mut root);
        })
        .unwrap();
    assert_collection_tree::<W, P>(&harness, &[]);
    for id in [replacement_id, a_id] {
        assert!(
            harness.get_widget_with_id(id).is_none(),
            "cleared child {id:?} must retire"
        );
    }
}

#[test]
fn collection_lifecycle_is_consistent_across_layouts() {
    use crate::widgets::{
        ChildAlignment, Flex, FlexParams, Grid, GridParams, GridTrackSize, IndexedStack, ZStack,
    };

    collection_lifecycle(Flex::row(), FlexParams::from(0.));
    collection_lifecycle(
        Grid::new()
            .with_columns([GridTrackSize::Auto; 3])
            .with_rows([GridTrackSize::Auto]),
        GridParams::new(),
    );
    collection_lifecycle(IndexedStack::new(), ());
    collection_lifecycle(ZStack::new(), ChildAlignment::ParentAligned);
}

#[test]
fn flex_spacer_replacement_registers_and_retires_only_real_widgets() {
    use crate::core::{CollectionError, CollectionWidget};
    use crate::layout::AsUnit;
    use crate::widgets::{Flex, Label};

    let mut harness = TestHarness::create(
        test_property_set(),
        Flex::row().with_spacer(10.px()).prepare(),
    );
    let child = Label::new("real").prepare();
    let id = child.id();
    harness
        .edit_root_widget(|mut root| {
            assert_eq!(
                Flex::insert_spacer(&mut root, 2, f64::NAN),
                Err(CollectionError::OutOfBounds { index: 2, len: 1 }),
                "out-of-range inputs are rejected before converting spacer parameters"
            );
            Flex::set(&mut root, 0, child, 0.).unwrap();
        })
        .unwrap();
    assert!(
        harness.get_widget_with_id(id).is_some(),
        "spacer-to-widget registers child"
    );
    assert_eq!(
        harness.root_widget().unwrap().children_ids().as_slice(),
        [id],
        "only the real widget is a child"
    );
    harness
        .edit_root_widget(|mut root| {
            Flex::set_spacer(&mut root, 0, 24.px()).unwrap();
            Flex::add_spacer(&mut root, 8.px());
            assert_eq!(root.widget.len(), 2, "spacers remain ordered slots");
            assert!(
                root.widget.children_ids().is_empty(),
                "spacers are not registered children"
            );
        })
        .unwrap();
    assert!(
        harness.get_widget_with_id(id).is_none(),
        "widget-to-spacer retires child"
    );
    harness
        .edit_root_widget(|mut root| Flex::clear(&mut root))
        .unwrap();
    assert!(
        harness.root_widget().unwrap().is_empty(),
        "clearing spacer-only layout empties slots"
    );
}
