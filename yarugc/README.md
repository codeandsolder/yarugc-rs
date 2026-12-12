# YARUGC — Yet Another Rust GUI Crate

Engine-owned retained UI. The retained UI core handles widget state, layout and events. A cached
window renders to a persistent transparent texture only when its root requests a
redraw. Native GPU producers can update other surfaces independently. A prepared
composition returned by the fallible `Compositor::prepare` reuses GPU placement buffers and texture bindings until geometry or
ordering changes. Preparation rejects mismatched devices and unsupported buffer sizes. The host draws it over its own scene and presents. The compositor does not select
a raster backend. Enable the optional `readouts` feature when the application
uses fixed-cell text; this activates the shared Vello Hybrid atlas.

## Shared text rendering

Ordinary text is shaped and positioned by Parley/HarfRust. When the host selects
Vello Hybrid, that renderer lazily rasterizes missing glyphs into bounded GPU atlas
pages. The same renderer supplies pinned glyph subsets to fixed-cell layers.
Use the same FontData identity, physical size and hinting policy to reuse entries.
Large or transformed outlines that cannot use the atlas remain GPU vector draws.

## Host integration

Native and browser hosts use the same cached windows, GPU compositor and retained
readouts. The host owns the wgpu adapter, device, queue, render target and event
loop. Browser integration uses WebGPU; it does not translate widgets into DOM
elements. The separate Xilem DOM backend remains available for DOM applications.

Use `InputRouter` with `PlacedWindow` entries in the same back-to-front order as
their composition layers. Forward host-physical pointer events; the router maps
coordinates and contact geometry through the actual affine placement, including
its clip, and dispatches to the topmost visible root. Masonry owns pointer
capture and hover state, so a captured widget still receives a release outside
its window without activating an occluded or clipped control. Route keyboard,
IME and clipboard events to the focused root; call `focus` on host activation
or before removing a focused root. The host still owns platform event translation,
IME and clipboard integration.

## Fixed-layout telemetry

- Resolve widget geometry with `CachedWindow::slot(widget_id)` after layout.
  `SlotGeometry` retains the content box, physical transform and ancestor clips.
  `Placement` supports arbitrary affine transforms and convex clipping.
- Create a `ReadoutRenderer` from the existing window renderer, shared
  `FontData`, `ReadoutStyle` and the desired alphabet. `ReadoutStyle` allows an
  explicit physical cell advance and variation coordinates, independent of the font’s natural spacing. `prepare` creates a retained `ReadoutBatch` for a window's slots.
- Use `ReadoutBatch::set_text` to update fixed-width, right-aligned glyph cells.
  It validates characters and capacity before mutation. No layout, shaping,
  allocation or geometry rebuilding is needed for a value update.
- `ReadoutBatch::render` clears and reconstructs damaged tiles in painter order
  into its persistent premultiplied surface; dense changes use a single full draw. Submit the encoder before changing values
  again. Ordinary complex/interactive text still uses Masonry/Parley.
- Compose the cached window surface, dynamic readout surface and any native GPU
  instrument surfaces in painter order. Reuse the prepared composition until
  placement/order/texture allocation changes. Reprepare slots after layout
  changes; prepare a new glyph subset when the desired physical font size changes.

Damage tracking is confined to the fixed-cell layer; ordinary window paint
is retained independently.
Docking and extraction of foreground/popup layers
above dynamic content are subsequent work. The compositor accepts straight or
premultiplied RGBA8 layers in painter order. Vello writes straight alpha; Hybrid writes premultiplied alpha. The
compositor premultiplies straight-alpha input before interpolation.

## Validation

On a machine with a working wgpu adapter:

```sh
cargo test -p yarugc --locked --features readouts -- --include-ignored --nocapture
```

The GPU regression fixtures verify composition over a host scene, alpha,
moving/clipping, resizing, and 256 visible Masonry grid readouts changing
magnitude/units without modifying layout or repainting the static surface.
The CPU timing printed by the readout test measures only value updates, not
formatting or GPU frame time.

### Browser regression

CI also runs the shared window and 256-readout GPU fixtures in Chromium using
WebGPU. GPU readback is asynchronous in the browser. The browser test requires
wasm-bindgen CLI matching Cargo.lock, Node.js and Chromium.

### Optimized telemetry benchmark

```sh
cargo test -p yarugc --locked --features readouts --release --test host_gpu -- --ignored --nocapture
```

The 256-visible-readout fixture measures preformatted string updates for 1, 8,
64 and 256 changing slots. On devices supporting encoder timestamp queries it
also measures dynamic-layer rasterization and two-layer host composition over
64 submissions, reporting median and p95 GPU intervals separately. It excludes
3D work, presentation, text formatting and CPU-to-GPU staging upload time.

### Experimental renderer comparisons

The alternate renderer and glyph-cell experiments live in [renderer-comparisons](../benchmarks/renderer-comparisons/README.md), independent of the compositor's normal dependency and test graph.

## Settings and scene reconstruction

Enable the `settings` feature for a retained `SettingsOverlay` shared by native
and browser hosts, using the same cached-window compositor and input router
as other engine windows.
The host supplies the initial/default settings, stable action IDs, supported
graphics capabilities, font context and theme. Settings-specific typography,
spacing and colors can be changed without replacing the editor. The host's
Masonry default properties style the interactive widgets.

- Use `SettingsOverlay::set_open` and `is_open` as the single source of modal
  visibility. Forward translated pointer events, keyboard events and host focus
  changes to the overlay. It owns capture precedence, Escape dismissal,
  input cancellation and closed-state input gating; the host suppresses scene
  interaction and clears held gameplay actions while the overlay is open.
  Call `resize` and `draw` at output resolution. The closed overlay does not draw.
  For a custom composition, `SettingsWindow` exposes the lower-level window and
  modal keyboard policy.
  Browser hosts enable `web-input` (the GPU-independent `yarugc-web-input` re-export) and use `web_input::BrowserInput` to translate
  the original DOM pointer and wheel events to the same `PointerEvent` path,
  preserving contact identity, button edges, pressure, contact geometry and
  scroll units. The host owns DOM listener registration and pointer capture;
  `web_input::keyboard` translates the actual DOM keyboard event.
- Call the overlay's `apply_pending` at a frame boundary, including close
  requests originating from its widgets. Its callback should prepare all
  new render targets/pipelines and input mappings before committing them.
  Persist the accepted settings in the host's configuration, keyed by stable
  action ID (physical key code and modifiers). A failed callback keeps the
  previous applied settings and retains the user's draft.
- The engine's `yarugc_engine::graphics` module provides `FrameReconstruction` with
  native, area-weighted SSAA, TAA and temporal upscaling. Render at
  `scene_extent()` into linear RGBA16F color, resolving multisampling first.
  Resolve to output resolution, tone map, then composite the native UI at
  output resolution. Recreate reconstruction and matching scene attachments
  on extent or graphics-mode changes. `SceneTarget` owns the matching attachments
  and reconstruction resources together.
- Temporal paths require the scene's motion/depth metadata attachment.
  See the `FrameReconstruction` API contract for its coordinate convention,
  jitter, history rejection and camera-cut invalidation. Do not advertise
  temporal modes in the menu before the host produces this attachment.
  This is a portable temporal reconstruction algorithm, not AMD FSR3 or
  frame generation.
- Use `GraphicsCapabilities::from_adapter` with the actual device, scene
  depth format, surface capabilities and motion-metadata availability.
  The editor enforces valid mode, scale, MSAA and VSync combinations.
  The host must still validate size and allocation before applying changes.

Regression tests: `cargo test -p yarugc --locked --features settings --lib`,
`cargo test -p yarugc --locked --features settings --test settings`, and
`cargo test -p yarugc-engine-tools --locked --test reconstruction_gpu -- --ignored`
(the last requires a working GPU adapter).

## Inspection sessions

Enable `inspection` for the device-independent `InspectionNavigation`
controller. With `settings`, `InspectionSession` combines the shared
comparison renderer with the retained settings overlay. A native or browser
host:

1. Constructs a `ComparisonScene` and `SettingsOverlay` with the same accepted
   graphics settings. Keep the navigation controller outside the GPU session
   so it survives device replacement.
2. Translates platform events into core pointer and keyboard events and routes
   them through the session. Modal transitions, focus loss and stale drawable
   geometry cancel captured interaction. Handle the returned navigation effect
   or application-specific shortcut.
3. Calls `prepare` with physical framebuffer dimensions and logical UI scale
   before acquisition, applies accepted presentation policy to its own
   surface, and encodes the session into the acquired target. Submit and
   present the recording before calling `RecordedInspection::mark_presented`.
   Modal visibility and input geometry are published by that frame token.
4. Consumes accepted settings snapshots for persistence and polls or awaits
   pending picks without retaining a mutable session borrow.

The browser adapter owns DOM translation, surface acquisition and asynchronous
device-failure notification; it does not duplicate scene or modal policy.
