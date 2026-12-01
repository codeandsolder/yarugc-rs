# Native profiler

A host-owned native secondary window and reusable GPU-rendered timeline panel for YARUGC. Run the live CPU/GPU example with `cargo run --release -p yarugc-profiler --example live`.

## Integration

Enable the engine's native `global_capture` once, instrument application threads with `profile(name, color, || ...)`, and create a `ProfilerWindow` from the host's window, surface, adapter, device, queue and shared font renderer. Route events by its window ID and call `request_redraw` at the desired update cadence. The host can instead embed `ProfilerPanel` into its own render pass. Each instrumented CPU thread gets a separate lane; engine compute worker scopes are automatically recorded when global capture is active. External sources can register independent lanes with `Capture::lane`.

Use the engine's asynchronous `TimestampRing` to resolve GPU intervals and `GpuClock` to translate raw tick pairs into nanoseconds. Uncalibrated GPU clocks use their own domain (`Capture::new_clock`), marked GPU*; the relative horizontal ruler does not imply CPU/GPU synchronization. A genuinely calibrated GPU clock can use `Clock::CPU`. No blocking GPU wait or per-event widget is required.

## Controls

- Mouse wheel over timeline: anchored zoom; wheel over lane headers or Shift+wheel: vertical scroll.
- Drag: pan; click event: inspect exact duration and freeze viewport; click lane header: collapse nesting.
- Space: pause/resume capture; F: follow live; Home: reset; /: edit filter, Enter: confirm, Escape: clear; arrows: pan/scroll.

## Rendering and retention

Bounded per-producer queues and bounded per-lane history report dropped and expired intervals. Sorted depth rows permit viewport queries, including overlapping long intervals. The renderer clips to the visible time range, coalesces subpixel intervals, and uses one instanced rectangle draw plus one shared-atlas glyph draw (20 and 16 bytes per instance respectively). GPU buffers are retained and only changed ranges are uploaded. Neither OS-wide sampling nor automatic CPU/GPU clock calibration is provided by this panel.
