# YARUGC — Yet Another Rust GUI Crate

A retained GPU UI and shared GPU-first simulation runtime. The host owns the
device, render loop and presentation; windows retain rasterized content and
independently updated GPU layers.

## Workspace

- [yarugc](yarugc): host-owned window composition, settings and readouts.
- [yarugc-engine](yarugc-engine): shared simulation, terrain and rendering runtime.
- [yarugc-profiler](yarugc-profiler): GPU and CPU trace capture and presentation.
- [yarugc-engine-tools](yarugc-engine-tools) and [yarugc-inspection-web](yarugc-inspection-web):
  native and browser inspection.
- [yarugc_ui_core](yarugc_ui_core), [yarugc_widgets](yarugc_widgets),
  [yarugc_imaging](yarugc_imaging): retained UI primitives, widgets and GPU adapters.
- [yarugc_view_core](yarugc_view_core), [yarugc_views](yarugc_views),
  [yarugc_app](yarugc_app), [yarugc_dom](yarugc_dom): reactive views and native/DOM adapters.
- [yarugc-web-input](yarugc-web-input): shared GPU-independent browser input translation.
- [yarugc_winit](yarugc_winit), [yarugc_diagnostics](yarugc_diagnostics),
  [yarugc_ui_testing](yarugc_ui_testing): optional host integration and test support.

The engine and retained UI are independently usable. Applications should depend
on the owning high-level API, not on independent Git revisions of its implementation crates.

## Development

Use the repository-pinned Rust toolchain and shared CI. See
[architecture](ARCHITECTURE.md) and each crate's documentation.

## Provenance and license

YARUGC incorporates and modifies [Linebender Xilem and Masonry](https://github.com/linebender/xilem).
Original copyright notices, contributor history and the [Apache-2.0 license](LICENSE)
are retained. The inherited implementation is maintained here, not fetched as upstream crates.
