# Native profiler

An embedded native secondary window and reusable GPU-rendered timeline panel. CPU capture uses Puffin; GPU capture uses wgpu-profiler. Both are upstream libraries, not parallel YARUGC recording implementations.

```sh
cargo run --release -p yarugc-profiler --example live -- --history-mib 64 --history-seconds 10
```

## Integration

The engine and viewer use Puffin directly, without imposing a mutually exclusive `profiling` feature on downstream crates. Use the `profiling/profile-with-puffin` feature for the host's existing `profiling::scope!` and `#[profiling::function]` instrumentation. Do not select another mutually exclusive `profiling` backend in the same binary. Ordinary tracing remains available for logging, but is no longer captured as profiling scopes.

Create one host-owned `Capture` before starting workers, then call `capture.attach_gpu(GpuContext { device, queue })` once if GPU timestamps are supported. Request the adapter's supported intersection with `GpuProfiler::ALL_WGPU_TIMER_FEATURES` when creating the device. Share the capture with `ProfilerWindow` or `ProfilerPanel`.

The application owns the frame boundary, including the profiler's own rendering:

1. Poll the device without waiting and call `capture.collect_gpu()` before preparing the next frame. In an idle event loop, poll only while `capture.has_pending_gpu()` and request a viewer refresh when retained history changes.
2. Use `Capture::encode_gpu(capture.as_ref(), label, &mut encoder, |encoder| ...)` for encoder regions. For individual passes, encode using the shared `capture.gpu_profiler()`, opening and closing upstream queries. Drop the borrow, call `capture.resolve_gpu(&mut encoder)`, then submit.
3. Call `ProfilerWindow::redraw(OverlayMode::Frame)` using the already completed capture. It records its own CPU preparation/encoding and GPU pass into the current frame when a presentation is due; unchanged snapshots and redundant above-monitor-refresh submissions are skipped. The secondary surface prefers mailbox instead of a second FIFO barrier.
4. After application and overlay submissions, and after the CPU scopes have exited, call `capture.finish_frame()` exactly once. Do not additionally call `profiling::finish_frame!()`. This closes the Puffin frame and starts asynchronous GPU mapping for that same host frame.

Route secondary-window input and redraw events directly to `ProfilerWindow::handle_event`. Its independent inspection mode does not produce new application frame marks or GPU queries. When the application is idle, `request_refresh(now)` schedules a redraw only if the retained history or recording state changed since the last presentation, including CPU-only captures. It returns a deadline when rate-limited, allowing the host to sleep rather than spin after a swapchain timeout. Do not force the game to render merely to inspect a completed snapshot.

Live mode selects the newest completed snapshot. When GPU work is still in flight, it may show the most recent earlier resolved frame; the status shows frame ID and lag. CPU and GPU data are joined by host frame ID, never by the arrival time of an asynchronous map. The GPU clock is independent and shown as GPU*, not a claim of nanosecond CPU/GPU synchronization.

## Controls

- Click the full-history frame-duration overview to inspect a frame (peak duration per pixel group); Page Up/Down steps through retained frames. F returns to live mode.
- Wheel over timeline: anchored zoom; wheel over lane headers or Shift+wheel: vertical scroll.
- Drag: pan; click event: inspect exact duration and freeze viewport; click lane header: collapse nesting.
- Space: pause/resume capture; Home: reset; /: edit filter, Enter: confirm, Escape: clear; arrows: pan/scroll.
- B opens an exact MiB/seconds editor; [ and ] halve/double memory budget; comma and period halve/double time budget. Hosts can also set exact `HistoryLimits` values via the capture or panel API.

## Rendering and retention

The host owns one rolling trace history, independent of window lifetime. The default global budget is 64 MiB of accounted decoded entries and ten seconds of completed frame history, whichever expires first. Whole older frames are evicted; oversized frames can omit individual intervals and report the loss. This is a decoded-history budget, not a hard process RSS cap: Puffin's active frame, shared scope metadata, allocation capacity, and GPU query/readback resources are separate. A paused capture keeps its retained frames.

The timeline has sorted nesting rows, viewport clipping, indexed jumps over subpixel runs, a retained rectangle instance buffer and GPU-positioned shared-atlas text runs. The native window uses one render pass with two draws: 20-byte rectangle instances and 32-byte text-run descriptors. Stable label glyph IDs are cached in an append-only GPU prefix; dynamic status text uses a mutable suffix. The shared vertex shader computes cell positions and clipping, so no CPU-positioned glyph instances are produced. Changed GPU ranges are uploaded. No per-event UI widgets, blocking GPU timer waits, or duplicate CPU capture backend. Long-running worker scopes are delivered when their outermost Puffin scope exits; instrumentation is not OS-wide sampling.

## Validation tools

The native demo accepts `--smoke-frames 30` to validate actual swapchain presentation, four worker lanes, and captured overlay GPU queries, then exit. Run on a real graphics session (Wayland/X11 with supported presentation); Xvfb without DRI3 cannot present Vulkan.


`cargo run -p yarugc-profiler --example headless` exercises real CPU and GPU scopes, the actual atlas/timeline pipelines and previous-frame self-capture on Vulkan without a window. Add `-- --frames 130 --warmup 10 --scopes 512` in release mode for steady-state CPU encode and isolated GPU pass p50/p95 with real captured intervals and peak instance counts. The benchmark intentionally waits for timestamp completion; normal rendering does not. `cargo run --release -p yarugc-profiler --example overhead` measures disabled versus enabled capture and collector overhead on 1, 4 and 16 threads.
