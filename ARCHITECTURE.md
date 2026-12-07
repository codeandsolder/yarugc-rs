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
