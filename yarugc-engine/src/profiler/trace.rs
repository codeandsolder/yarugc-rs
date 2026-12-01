// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Bridge the existing tracing ecosystem to the native timeline.
//! Enter/exit pairs measure execution, not async span lifetime.

use std::{
    cell::RefCell,
    sync::{Arc, Weak},
};
use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    span::Id,
};
use tracing_subscriber::{Layer, layer::Context, registry::LookupSpan};

use super::{Capture, Producer, Span};

const FRAME_COLOR: u32 = u32::from_le_bytes([234, 188, 94, 255]);
const PALETTE: [[u8; 4]; 8] = [
    [59, 141, 216, 255],
    [45, 154, 117, 255],
    [144, 99, 202, 255],
    [187, 124, 66, 255],
    [65, 156, 169, 255],
    [189, 82, 124, 255],
    [112, 137, 200, 255],
    [125, 151, 77, 255],
];

/// A composable tracing subscriber layer for one native capture.
/// Install alongside the host's log and optional Tracy layers. No global
/// subscriber is installed by YARUGC, and no socket or Tracy server is needed.
#[derive(Debug)]
pub struct TraceLayer {
    capture: Capture,
    identity: Arc<()>,
}

impl TraceLayer {
    /// Construct a layer sharing a capture with the profiler panel.
    #[must_use = "Use the new result."]
    pub fn new(capture: Capture) -> Self {
        Self {
            capture,
            identity: Arc::new(()),
        }
    }

    fn with_thread(&self, create: bool, action: impl FnOnce(&mut ThreadTrace)) {
        // try_with permits tracing from thread-local destructors without panic.
        let _ = THREADS.try_with(|threads| {
            let Ok(mut threads) = threads.try_borrow_mut() else {
                return;
            };
            if let Some(thread) = threads
                .iter_mut()
                .find(|thread| std::ptr::eq(thread.identity.as_ptr(), Arc::as_ptr(&self.identity)))
            {
                action(thread);
                return;
            }
            if create {
                // A scoped subscriber can be replaced without retaining its
                // producer forever on the next active trace of this thread.
                threads.retain(|thread| thread.identity.strong_count() != 0);
                let mut thread = ThreadTrace {
                    identity: Arc::downgrade(&self.identity),
                    producer: None,
                    stack: Vec::new(),
                };
                action(&mut thread);
                threads.push(thread);
            }
        });
    }
}

thread_local! {
    static THREADS: RefCell<Vec<ThreadTrace>> = const { RefCell::new(Vec::new()) };
}

#[derive(Debug)]
struct Entered {
    id: Id,
    // Preserve suppressed recursive entries to match their own exits even
    // when recording toggles with an outer instance still entered.
    span: Option<Span>,
}

#[derive(Debug)]
struct ThreadTrace {
    identity: Weak<()>,
    producer: Option<Producer>,
    stack: Vec<Entered>,
}

impl ThreadTrace {
    fn enter(&mut self, capture: &Capture, id: &Id, meta: Option<&Metadata<'static>>) {
        let span = meta.and_then(|meta| {
            let producer = self.producer.get_or_insert_with(|| capture.thread());
            // The common case is a stack push. Non-LIFO exits leave holes;
            // subsequent entries cannot reuse a row still occupied.
            let depth = self
                .stack
                .iter()
                .rev()
                .find_map(|entry| entry.span.map(|span| span.depth));
            let Some(depth) = depth.map_or(Some(0), |depth| depth.checked_add(1)) else {
                producer.report_dropped(1);
                return None;
            };
            let start = capture.now();
            Some(Span {
                start,
                end: start,
                name: meta.name(),
                depth,
                color: color(meta.target()),
            })
        });
        self.stack.push(Entered {
            id: id.clone(),
            span,
        });
    }

    fn exit(&mut self, capture: &Capture, id: &Id) {
        let entry = if self.stack.last().is_some_and(|entry| entry.id == *id) {
            self.stack.pop()
        } else {
            self.stack
                .iter()
                .rposition(|entry| entry.id == *id)
                .map(|index| self.stack.remove(index))
        };
        if let Some((mut span, producer)) = entry
            .and_then(|entry| entry.span)
            .zip(self.producer.as_ref())
        {
            span.end = capture.now();
            // The interval was admitted at entry. Finish it even if recording
            // was paused before this exit.
            producer.send(span);
        }
    }

    fn frame(&mut self, capture: &Capture) {
        let start = capture.now();
        self.producer
            .get_or_insert_with(|| capture.thread())
            .send(Span {
                start,
                end: start,
                name: "Frame boundary",
                depth: 0,
                color: FRAME_COLOR,
            });
    }
}

fn color(target: &str) -> u32 {
    // Stable across runs; no per-span allocations or category registry lock.
    let index = target
        .bytes()
        .fold(0_u8, |hash, byte| hash.rotate_left(5) ^ byte);
    u32::from_le_bytes(PALETTE[usize::from(index) % PALETTE.len()])
}

#[derive(Default)]
struct FrameMark(bool);

impl Visit for FrameMark {
    fn record_bool(&mut self, field: &Field, value: bool) {
        if field.name() == "tracy.frame_mark" {
            self.0 = value;
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

impl<S> Layer<S> for TraceLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_enter(&self, id: &Id, ctx: Context<'_, S>) {
        let meta = if self.capture.recording() {
            ctx.metadata(id)
        } else {
            None
        };
        // Track paused entries even before the first captured span, without
        // registering an idle lane. Repeated IDs then match across pause/resume.
        self.with_thread(true, |thread| thread.enter(&self.capture, id, meta));
    }

    fn on_exit(&self, id: &Id, _ctx: Context<'_, S>) {
        self.with_thread(false, |thread| thread.exit(&self.capture, id));
    }

    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if self.capture.recording()
            && event
                .metadata()
                .fields()
                .field("tracy.frame_mark")
                .is_some()
        {
            let mut mark = FrameMark::default();
            event.record(&mut mark);
            if mark.0 {
                self.with_thread(true, |thread| thread.frame(&self.capture));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiler::History;
    use std::num::NonZeroUsize;
    use tracing_subscriber::prelude::*;

    fn capture() -> Capture {
        Capture::new(NonZeroUsize::new(64).unwrap())
    }

    #[test]
    fn profiling_macros_and_frame_marks() {
        let capture = capture();
        let subscriber = tracing_subscriber::registry().with(TraceLayer::new(capture.clone()));
        tracing::subscriber::with_default(subscriber, || {
            profiling::scope!("outer");
            {
                profiling::scope!("inner");
            }
            profiling::finish_frame!();
            tracing::event!(tracing::Level::INFO, tracy.frame_mark = false);
            tracing::info!("ordinary logging is not a timeline event");
        });
        let mut history = History::new(capture, NonZeroUsize::new(64).unwrap());
        assert!(history.collect().unwrap());
        let lane = &history.lanes()[0];
        let outer = lane
            .visible(0, 0, u64::MAX)
            .find(|span| span.name == "outer")
            .unwrap();
        let inner = lane.visible(1, 0, u64::MAX).next().unwrap();
        assert_eq!(inner.name, "inner");
        assert!(outer.start <= inner.start && inner.end <= outer.end);
        assert_eq!(
            lane.visible(0, 0, u64::MAX)
                .filter(|span| span.name == "Frame boundary")
                .count(),
            1
        );
    }

    #[test]
    fn repeated_entry_and_pause_pair_correctly() {
        let capture = capture();
        let subscriber = tracing_subscriber::registry().with(TraceLayer::new(capture.clone()));
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("recursive");
            let outer = span.enter();
            capture.set_recording(false);
            let suppressed = span.enter();
            capture.set_recording(true);
            drop(suppressed);
            let nested = span.enter();
            drop(nested);
            capture.set_recording(false);
            drop(outer);
        });
        let mut history = History::new(capture, NonZeroUsize::new(64).unwrap());
        assert!(history.collect().unwrap());
        let lane = &history.lanes()[0];
        let outer = lane.visible(0, 0, u64::MAX).next().unwrap();
        let inner = lane.visible(1, 0, u64::MAX).next().unwrap();
        assert!(outer.start <= inner.start && inner.end <= outer.end);
        assert_eq!(lane.visible(0, 0, u64::MAX).count(), 1);
        assert_eq!(lane.visible(1, 0, u64::MAX).count(), 1);
    }

    #[test]
    fn shared_span_execution_on_distinct_threads() {
        let capture = capture();
        let dispatch = tracing::Dispatch::new(
            tracing_subscriber::registry().with(TraceLayer::new(capture.clone())),
        );
        let span = tracing::dispatcher::with_default(&dispatch, || tracing::info_span!("poll"));
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let dispatch = dispatch.clone();
                let span = span.clone();
                scope.spawn(move || {
                    tracing::dispatcher::with_default(&dispatch, || span.in_scope(|| {}))
                });
            }
        });
        let mut history = History::new(capture, NonZeroUsize::new(64).unwrap());
        assert!(history.collect().unwrap());
        assert_eq!(history.lanes().len(), 2);
        for lane in history.lanes() {
            assert_eq!(lane.visible(0, 0, u64::MAX).next().unwrap().name, "poll");
        }
        assert_ne!(
            history.lanes()[0].info().name,
            history.lanes()[1].info().name
        );
    }
}
