# YARUGC architecture

The runtime is split by ownership, not by upstream project identity.

- `yarugc-engine`: simulation, terrain, shared GPU resource residency, scene attachments and reconstruction. It must remain usable without a UI or native event loop.
- `yarugc`: host-owned retained UI surfaces, input routing, composition, readouts and settings.
- `yarugc-profiler`: CPU/GPU trace capture and presentation; capture is independent of the inspection frontend.
- `yarugc-engine-tools` and `yarugc-inspection-web`: native and WebGPU inspection of the same runtime.
- `yarugc_ui_core`: retained widget state, layout, event routing and accessibility.
- `yarugc_widgets`: reusable controls and themes; depends on the retained core.
- `yarugc_imaging`: GPU backend adapters, separate from widget state and layout.
- `yarugc_view_core` and `yarugc_views`: declarative view identity and native retained-view implementation.
- `yarugc_winit` and `yarugc_app`: optional native platform and convenience application layers.
- `yarugc_dom`: DOM adapter for reactive views; not the WebGPU inspection runtime.
- `yarugc-web-input`: GPU-independent DOM-to-ui-events adapter shared by HTML/SVG views and WebGPU canvas hosts.
- `yarugc_ui_testing` and `yarugc_diagnostics`: headless regression harness and opt-in diagnostics.

Applications use the high-level ownership APIs. For example, the retained UI
exposes `yarugc::ui`, `yarugc::widgets` and `yarugc::imaging`. Consumers do
not independently pin these implementation crates. Settings consume the engine's
graphics model; the engine does not depend on the UI. SceneTarget pairs scene
attachments with their reconstruction resources. Platform support, the DOM
adapter, and diagnostics remain opt-in. The tree arena is a small internal
data-structure dependency.

Terrain topology belongs to Planetmap; deterministic placement and procedural
foliage geometry belong to Proland. They are shared through the engine API
rather than independently pinned by applications.

## GPU upload ownership and telemetry

The backend-neutral `yarugc-upload` workspace crate is the sole application
host-to-GPU ingress: initialized buffers and textures, queue writes,
recorded staging, discontiguous initialization and mapped streaming leases.
Engine and UI share the same source-keyed byte counters and TRACE events.
The inspection panel samples cumulative counters without resetting them.
GPU copies and readback are deliberately excluded; counters measure supplied
host payload, not bus bandwidth or third-party renderer internals.
Contiguous and discontiguous initialized buffers share a fallible mapped
allocation path; empty and zero-only allocations do not upload payloads.
A recorded staging copy is prepared before tracked resource reservations,
so mapping failure cannot publish an initialized destination.

## Device negotiation

The shared GPU boundary owns `DeviceRequest`, independent of the retained
UI and simulation engine. Native Winit, headless engine tools and WebGPU use
the same explicit requirements, independently optional features, indivisible
required and optional capability profiles and limit expansion policy. A profile enables its
required feature group, minimum limits, adapter-class restriction and optional
extensions together. Trace capture declares shared-memory leases, timestamp
queries and descriptor-array capacity through the same request; no host
needs to independently negotiate trace features and limits. Required limits are
validated before expansion; requesting maximum buffer capacity or all adapter
limits cannot conceal an unmet minimum. Winit freezes the application request
on first creation, reuses it across device incarnations and adds only its own
optional renderer capability. Native adapter selection, including Winit's display-backed instance, uses the same
request as creation, including required limits and capability profiles; an explicit adapter name/type never weakens
requirements. Event-loop and surface ownership remain host policy.

## Device incarnation health

Install one `yarugc_upload::device_health::DeviceHealth` observer when
creating a device. Cloned handles share the first typed terminal diagnostic.
The observer publishes the diagnosis before waking the platform, once per
incarnation, without requiring a scheduled frame. Winit observes device loss
and retains native validation behavior; the WebGPU host treats uncaptured
errors as terminal because submission does not report them synchronously.
Scoped validation is not terminal. Known failed devices reject new browser
GPU work and never publish another frame or pick. Winit exposes the shared
health handle at device announcement and delivers the typed failure when
retiring that incarnation. The profiler receives the host's health handle,
rejecting work on failed devices without replacing the owner's callback.

## Platform presentation ownership

The shared `yarugc_upload::swapchain::Swapchain` owns the physical surface,
configuration and acquisition state for one retained device incarnation,
without owning an event loop or selecting the device.
A frame lease borrows it until presentation or discard, preventing surface
reconfiguration while an acquired image remains live. Zero extents suppress
acquisition; suboptimal frames are usable and defer reconfiguration; outdated
configurations request one immediate retry; lost surfaces get one replacement
attempt until a frame is presented, including failed platform creation. Hidden
surfaces defer recovery without spending the attempt. Native Winit, profiler
and WebGPU inspection hosts consume the same recovery allowance; Winit retains
it across whole-swapchain destruction. Platform hosts create the actual surface,
select capabilities, schedule frames and own device-incarnation recovery.
The swapchain retains ordered presentation preferences, reselects a compatible
mode on surface replacement, and preserves the exact renderer configuration.
Winit validates explicit live requests before retaining their fallback policy;
the profiler prefers Mailbox then AutoNoVsync, allowing a changed display to
recover without unnecessarily replacing the renderer.
Every swapchain and acquired frame retains the device's existing health
observer. Configuration, acquisition and presentation return the original
typed terminal failure instead of continuing on a known failed incarnation.
A successful presentation renews the recovery allowance only if the device
has no observed terminal failure.

## GPU resource ownership

Tracked GPU stages take a single mutable Recording, which owns both the
encoder and publication identity. Dropping an unsubmitted recording abandons
its updates; submitting publishes them in queue order, independently of
completion. Readbacks require the producing submission. Shared storage
allocations retain a common access state across cached bindings: an entire
stage reserves all inputs and outputs before encoding, and unrelated pending
readers or writers cannot be overwritten. Body integration, presentation
history, mesh pose composition, contact queries and impulse application use
the same storage ownership. CPU updates of tracked storage are encoded copies,
not immediate queue writes. Raw bindings are available for custom kernels;
their accesses must participate in the recording contract.

## Inherited implementation

The UI core and declarative view system originated in Linebender's
[Xilem/Masonry](https://github.com/linebender/xilem) project. See the retained
[widget architecture](yarugc_widgets/ARCHITECTURE.md) and
[reactive view architecture](yarugc_app/ARCHITECTURE.md) for lower-level
details. The original contributor history and Apache-2.0 license are preserved.

## Platform input translation

Native Winit and DOM adapters translate platform event data into the same
`ui_events` pointer and keyboard types. The published event family owns the
single tap-series recognizer. Button and pointing-device identities, contact
overlap, actual coalesced motion, logical-pixel distance, timestamps and
cancellation determine counts independently of platform click hints.
Unidentified pointer edges are ignored before retained focus, capture and
widget dispatch; keyboard/accessibility activation remains a separate action.
Native touch contacts and browser touch contacts both carry primary button
edges and held masks; native pressure is normalized in the shared event
family. The retained profiler panel consumes the same typed input events,
with text commits supplied separately. Actual coalesced samples participate
in inspection and profiler drag recognition, while predicted and pre-press
samples do not. A common core `DragTracker` owns chronological sample
acceptance, sticky thresholds and incremental displacement for inspection,
profiler and retained canvas. Consumers choose coordinate units and apply
their own effects; only actual pointer samples are dispatched into retained
state. Both HTML/SVG reactive views and retained GPU canvas hosts depend on the
same independent browser translator, preserving typed input without activating
the retained GPU graph in DOM-only applications. HTML/SVG uses viewport CSS
coordinates at unit scale; GPU canvas mapping uses its actual framebuffer.
BrowserInput owns logical DOM contact retirement, so implicit capture loss
after release preserves completed tap history and late releases/chords do not
resurrect cancelled contacts. HTML/SVG pointer views retire contacts and release
physical capture on owner-window blur, element replacement or teardown.
Surviving views receive each stable cancellation identity; late events from
the retired registration cannot affect the replacement. CapturedBrowserInput
ties physical capture leases to the accepted logical contact lifetime for both
HTML/SVG and managed GPU canvas hosts. Reset, coordinate invalidation and
surface loss release the same leases, without a second host-side contact set.
Hosts retain listener, focus and event-loop ownership.

InspectionNavigation exposes an input revision for global contact retirement
distinct from ordinary contact completion. Session layout, mesh, modal and
surface invalidation advance it, as do programmatic camera/selection changes.
Browser controls synchronize capture leases at the shared navigation mutation
boundary, including errors that invalidate geometry. Individual pointer
cancellation does not retire other contacts. Successful mesh uploads cancel
held interaction immediately; rejected uploads and visual-only selection
updates preserve it. Managed host callbacks report programmatic drag
retirement outside the mutable state borrow.

NativeInput in yarugc-native-input extends the common Winit reducer with
retained focus and IME events and filters synthetic keyboard edges once.
Winit's widget host and the profiler consume the same translation while
retaining their own shortcut and committed-text routing policies.
The same native text service maps editor paste shortcuts and root IME/
clipboard commands to the actual selected display. It is independent of
GPU resource ownership.

ScrollPolicy resolves normalized content-motion scroll deltas into logical
vectors. Pixel input divides by the destination scale; line and page policies
remain in logical units, so DPI is not applied twice. Portal, VirtualScroll,
Canvas, selector menus and inspection navigation use the same conversion
and reject nonfinite/overflowed input; widgets retain their own axis and
boundary routing, while scene zoom retains its distinct sensitivity.

## Retained animation timing

RenderRoot owns the monotonic animation clock. Winit and composited UI roots
advance it at host frame boundaries; repeated or stale continuing timestamps
cannot advance a widget twice. Idle, hidden and closed intervals are not
charged to a new or resumed animation. CachedWindow refresh remains independent
of clock advancement so multiple refreshes within one frame are safe. Settings
overlays and action panels advance their retained widgets and expose pending
animation demand. Inspection presentation requests another host frame while
either modal animation or temporal reconstruction remains active.

## Browser qualification

Browser regressions are Rust tests using the version-matched `wasm-bindgen-test` runner and real Chromium/WebDriver. GPU tests explicitly select SwiftShader or Vulkan; DOM tests use typed web-sys event constructors and inspect retained nodes directly. Only generated wasm-bindgen runtime/test glue is JavaScript; there are no handwritten JavaScript sources.

## Portable pixel presentation

`yarugc_imaging::texture_render::RetainedTarget` owns the device incarnation,
RGBA8 intermediate texture, view and content alpha representation. Both the
retained compositor and Winit allocate through this checked boundary. Empty or
oversized dimensions are rejected before creating a WGPU resource; a failed
native resize preserves the previous intermediate target and presentation extent.
The renderer consumes the owned target directly and rejects incompatible
frame extents or alpha representations before invoking a backend.

The shared imaging `select_surface_alpha` negotiates the compositor's supported alpha representation; platform-specific fallback policy is supplied by the host. `TextureBlitter` encodes one-to-one presentation with explicit straight/premultiplied alpha conversion. Native windows reuse its source binding until their intermediate texture is reallocated. Browser and native GPU pixel-readback contracts verify the same conversion and rebinding. It is independent of window/canvas ownership and does not resample or color-manage textures.

RenderRoot records the visual layer plan, physical extent and DPI in a
RootFrame after rewrite passes. Both native and composited hosts allocate
and flatten from that same snapshot; native animation/layout now runs before
surface selection, avoiding intermediate targets sized for a previous frame.
Hidden roots retain pending widget animation without driving the host loop.

InputRouter reports both the selected UI root and widget handling. A blank
or clipped overlay cannot pass a hit to the underlying host scene; capture
and cancellation remain routed by the same root identity. Independent
contacts in different roots cannot cancel each other through keyboard
focus transfer; explicit host blur cancels all captures. Modal routers
retain keyboard focus on a miss while the host suppresses scene input.

Reconstructed scrollable panels initialize the Portal with their previous
logical viewport position. The first layout clamps it to the new content
bounds; hit testing and the first paint see the restored geometry. No
intermediate GPU paint at the unscrolled position is required.

CompositionCache derives invalidation from the compositor identity, target
extent, ordered surface bindings and complete affine placements, including
clips. Content changes alone keep the prepared geometry. Empty targets and
layer lists retire old bindings. Settings and action overlays use this cache
and the compositor's shared load/store overlay pass; no caller tracks manual
texture-reallocation flags to decide whether composition is valid.

### Managed browser inspection host

Asynchronous comparison picks use revocable one-shot ownership. Scene
supersession closes the current query's retirement channel and wakes an
already suspended staging map instead of waiting for GPU completion. The
shared device-health guard wakes all pending operations on the original
terminal failure; dropping unfinished work releases its staging map.
Native polling and asynchronous browser completion use the same retirement
identity and never publish a superseded result.

InspectionHost in yarugc-inspection-web owns the canvas, retained navigation, animation-frame coalescing, resize observation, input capture, modal routing, and the optional GPU viewport. Applications supply model data and chrome, persist settings, and consume typed CanvasEvent notifications (or the corresponding JavaScript callback). Callbacks run outside the retained-state borrow; asynchronous picks are qualified against the current frame and GPU incarnation. Terminal device loss retires only the renderer, preserving CPU projection and navigation. Dropping the host removes its DOM listeners, resize observer and scheduled animation frame. Manual inspection clients can use the lower-level viewport and typed pick API.
