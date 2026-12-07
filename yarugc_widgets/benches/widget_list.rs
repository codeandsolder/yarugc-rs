// Copyright 2026 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

//! Measure creation and painting costs for large widget lists.

use divan::Bencher;
use yarugc_ui_testing::{TestHarness, TestHarnessParams};
use yarugc_widgets::core::{CollectionWidget, NewWidget};
use yarugc_widgets::theme::default_property_set;
use yarugc_widgets::widgets::{Flex, FlexParams, Label, Prose};

// TODO - Improve performance and add tests for 100_000 children.

#[divan::bench(args = [100, 1_000, 10_000])]
fn widget_list_create(bencher: Bencher<'_, '_>, children: u64) {
    let bencher = bencher.with_inputs(|| {
        let root_widget = NewWidget::new(Flex::column());
        TestHarness::create_with(
            default_property_set(),
            root_widget,
            TestHarnessParams::default(),
        )
    });

    bencher.bench_refs(|harness| {
        let edited = harness.edit_root_widget(|mut root| {
            for _ in 0..children {
                Flex::add(
                    &mut root,
                    NewWidget::new(Label::new("Hello")),
                    FlexParams::default(),
                );
            }
        });
        assert!(edited.is_some(), "benchmark root must be a Flex widget");
    });
}

// TODO - `args = 100_000` panics.
#[divan::bench(args = [100, 1_000, 10_000])]
fn widget_list_paint(bencher: Bencher<'_, '_>, children: u64) {
    let bencher = bencher.with_inputs(|| {
        let root_widget = NewWidget::new(Flex::column());
        let mut harness = TestHarness::create_with(
            default_property_set(),
            root_widget,
            TestHarnessParams::default(),
        );

        let edited = harness.edit_root_widget(|mut root| {
            for _ in 0..children {
                Flex::add(
                    &mut root,
                    NewWidget::new(Label::new("Hello")),
                    FlexParams::default(),
                );
            }
        });
        assert!(edited.is_some(), "benchmark root must be a Flex widget");

        // Set up a wgpu context before benching
        // Fill the paint cache.
        let rendered = harness.render();
        assert!(
            rendered.is_ok(),
            "benchmark rendering failed: {:?}",
            rendered.err()
        );

        harness
    });

    bencher.bench_refs(|harness| {
        let rendered = harness.render();
        assert!(
            rendered.is_ok(),
            "benchmark rendering failed: {:?}",
            rendered.err()
        );
    });
}

#[divan::bench(args = [100, 1_000, 10_000])]
fn widget_list_paint_clipped(bencher: Bencher<'_, '_>, children: u64) {
    let bencher = bencher.with_inputs(|| {
        let root_widget = NewWidget::new(Flex::column());
        let mut harness = TestHarness::create_with(
            default_property_set(),
            root_widget,
            TestHarnessParams::default(),
        );

        let edited = harness.edit_root_widget(|mut root| {
            for _ in 0..children {
                Flex::add(
                    &mut root,
                    NewWidget::new(Prose::new("Hello").with_clip(true)),
                    FlexParams::default(),
                );
            }
        });
        assert!(edited.is_some(), "benchmark root must be a Flex widget");

        // Set up a wgpu context before benching
        // Fill the paint cache.
        let rendered = harness.render();
        assert!(
            rendered.is_ok(),
            "benchmark rendering failed: {:?}",
            rendered.err()
        );

        harness
    });

    bencher.bench_refs(|harness| {
        let rendered = harness.render();
        assert!(
            rendered.is_ok(),
            "benchmark rendering failed: {:?}",
            rendered.err()
        );
    });
}

// ---

fn main() {
    // Run registered benchmarks.
    divan::main();
}
