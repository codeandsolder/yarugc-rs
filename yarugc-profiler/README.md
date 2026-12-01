# Native profiler

A host-owned native secondary window and reusable GPU-rendered timeline panel for YARUGC. Run the live CPU/GPU example with `cargo run --release -p yarugc-profiler --example live`.

## Integration

Create a shared `Capture`, install its `TraceLayer` in the host tracing subscriber before launching workers, and create a `ProfilerWindow` from the host's window, surface, adapter, device, queue and shared font renderer. Route events by its window ID and call `request_redraw` at the desired update cadence. The host can instead embed `ProfilerPanel` into its own render pass. Each instrumented CPU thread gets a separate lane; existing `profiling::scope!`, `#[profiling::function]`, `profiling::finish_frame!`, and ordinary tracing spans are captured without duplicate instrumentation. External sources can register independent lanes with `Capture::lane`.

```rust
use std::num::NonZeroUsize;
use tracing_subscriber::prelude::*;
use yarugc_profiler::profiler::{Capture, TraceLayer};

let capture = Capture::new(NonZeroUsize::new(8192).unwrap());
tracing_subscriber::registry()
    .with(TraceLayer::new(capture.clone()))
    .try_init()?;
// Pass capture to the profiler panel/window; existing instrumentation works.
```

Set the `profiling/profile-with-tracing` Cargo feature in the application, not `profiling/profile-with-tracy`: those backends are mutually exclusive. To also use Tracy, compose a `tracing_tracy::TracyLayer` on the same registry (or enable `masonry_diagnostics/tracy` and compose the native layer onto its default subscriber). A host can add per-layer filters for hot or noisy targets. The native layer records enter/exit execution slices rather than an async span's total lifetime; it does not record ordinary logging events. Frame marks become zero-duration timeline markers.

Use the engine's asynchronous `TimestampRing` to resolve GPU intervals and `GpuClock` to translate raw tick pairs into nanoseconds. Uncalibrated GPU clocks use their own domain (`Capture::new_clock`), marked GPU*; the relative horizontal ruler does not imply CPU/GPU synchronization. A genuinely calibrated GPU clock can use `Clock::CPU`. No blocking GPU wait or per-event widget is required.

## Controls

- Mouse wheel over timeline: anchored zoom; wheel over lane headers or Shift+wheel: vertical scroll.
- Drag: pan; click event: inspect exact duration and freeze viewport; click lane header: collapse nesting.
- Space: pause/resume capture; F: follow live; Home: reset; /: edit filter, Enter: confirm, Escape: clear; arrows: pan/scroll.

## Rendering and retention

Bounded per-producer queues and bounded per-lane history report dropped and expired intervals. Sorted depth rows permit viewport queries, including overlapping long intervals. The renderer clips to the visible time range, coalesces subpixel intervals, and uses one instanced rectangle draw plus one shared-atlas glyph draw (20 and 16 bytes per instance respectively). GPU buffers are retained and only changed ranges are uploaded. Neither OS-wide sampling nor automatic CPU/GPU clock calibration is provided by this panel.
