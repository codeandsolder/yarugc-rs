# Native profiler

Embedded native secondary window and reusable GPU-rendered timeline panel on the host device. CPU scope guards emit fixed 24-byte timestamp records into a 384-byte per-lane write combiner, flushed into the owned mapped lease in contiguous batches. Integrated-memory devices retain the leases until eviction; discrete devices copy into device-local history and return the staging leases. GPU queries resolve and pack native tick intervals and bounds on the device. There is no CPU interval collector.

## Integration

1. Request `TraceCapture::optional_features(&adapter)` when creating the host device. Create a shared `TraceCapture::new(gpu, &adapter, CaptureOptions::default())`.
2. Instrument CPU work with `yarugc_engine::trace_function!()` and `trace_scope!("label")`. Worker threads may call `trace::prepare_thread()` before measured work to allocate their lane.
3. Instrument GPU encoder regions with `TraceCapture::encode_gpu`, and pass-boundary queries with `with_gpu_frame` and `GpuPassTimestamps`. The latter also works on devices without arbitrary encoder timestamps.
4. Create a `ProfilerWindow` using the host device, queue, shared capture, native window target and the same `DeviceHealth` observer handle installed at device creation. The secondary window never installs another callback. A known failed device rejects frame submission and trace publication. Route its events separately; call `finish_host_frame()` once after application submissions and CPU scope exit. It fuses trace publication into the overlay submission when presented, or publishes the trace alone when presentation is skipped. Inspection redraws do not create new frame epochs.
5. For an embedded panel, call `capture.submit_frame(encoder)` to submit the final encoder with trace publication, then `panel.after_submit()`. If all commands were already submitted, call `capture.finish_frame()` instead. Do not separately finish a frame handled by the native profiler window. Normal rendering does not wait for or read back timestamp results.

## Input integration

The retained panel accepts the same translated `PointerEvent` and
`KeyboardEvent` types as Yarugc's native and DOM adapters. Embedded hosts call
`pointer_event`, `keyboard_event`, `text_input` for independent committed text,
and `cancel_pointer` on focus/capture loss. The panel owns drag and editor
policy; the host owns pointer capture, platform event translation, and redraws.
Winit's secondary window uses the shared native event reducer and forwards
committed key/IME text without deriving text from physical keys.

## Controls

- Wheel: zoom about pointer; Shift+wheel or wheel over lane headers: scroll rows. Drag: pan. Click lane name: collapse/expand.
- Click frame strip or Page Up/Down: inspect retained frame; click event: select; hover: inspect. F: live; H: fit retained history; Home: reset; Space: pause/resume; /: name filter.
- B: exact MiB, seconds, optional frame slots. Brackets change memory, comma/period change duration. Physical ring resizing clears history; duration-only changes preserve retained intervals within the new limit.

- Click GPU uploads (or U) to switch the same viewport to per-source host payload counters; wheel scrolls, Timeline or U returns to history. Capture continues independently.

## Storage and rendering

Default physical trace buffer ceiling: 64 MiB, 10 seconds, 600 frame slots, up to 16 CPU lanes, 128 GPU scope pairs/frame. Equal lane capacities are derived from the ceiling; excessive events are counted as omitted. Duration and frame count bound retention separately. The ceiling excludes driver overhead, callsite metadata and rendering resources. GPU timestamps use their independent clock and native period; no assumed CPU/GPU clock calibration.

The CPU prepares lane/frame metadata, controls and draw-directory entries, not individual interval rectangles or label positions. A single GPU compute pass clips original records against the viewport and emits ordered packed rectangle instances plus bounded shared-atlas glyph cells. The render pass draws four-vertex instanced bars from device-local geometry pages and glyphs indirectly. Retained blocks sharing a lane and output page are dispatched in batches of up to 64 blocks. Native descriptor arrays allow independent shared-memory leases to participate without copying; resident VRAM rings batch through the same directory without descriptor arrays. Hosts call `TraceCapture::configure_limits` alongside `optional_features` during device creation. Dense opaque views reduce overlapping interval coverage to deterministic pixel winners using a GPU range-max tree (logarithmic wide-interval updates), bounding rectangle instances by physical pixel columns and visible rows. Sparse or translucent views keep exact ordered rectangles. Dense picking reuses the already computed screen-space winner tree and batch directory to fetch the exact original record, without rescanning events. Sparse picking uses conservative block bounds and the same exact clipping function. One render pass draws background/ruler, intervals, generated labels and control text. Targeted hover/selection maps one 48-byte GPU result asynchronously. Pausing drains the last in-flight CPU writes once and retains history; live frame publication never waits on producers.

## Validation

`cargo run -p yarugc-profiler --example headless` exercises real CPU/GPU capture and previous-frame rendering. Release arguments `-- --frames 130 --warmup 10 --scopes 512` measure CPU encode, separate GPU preparation/render and fused submission/handoff times; only the diagnostic path waits and reads records. Add `--history` to fit the complete retained timeline before each overlay and stress dense views. `cargo run --release -p yarugc-profiler --example overhead` measures disabled versus enabled capture and handoff on 1, 4 and 16 threads with omission accounting and worker-local nanoseconds per scope. The native examples accept `--adapter <name substring>` for explicit physical GPU selection. `cargo run -p yarugc-profiler --example live -- --smoke-frames 30` verifies actual native presentation and four worker lanes.
