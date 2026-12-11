# yarugc_imaging

GPU adapters for retained imaging scenes, texture rendering and backend selection.

Host-neutral GPU rendering of retained Masonry scenes. The core supplies the
validated `yarugc_ui_core::app::PreparedFrame` for GPU and CPU rasterizers.

The host provides its adapter, device, queue and texture; the adapter owns only
the renderer state and backend-specific GPU conversion. Vello and Vello Hybrid are available
on both native and browser WebGPU. Skia is available on supported native
targets. Select the backend explicitly using `texture_render::Renderer::new(Backend)`
and enable its Cargo feature. No concrete renderer is enabled by default.

CPU image rendering and headless device initialization are not responsibilities
of this adapter. Native tests requiring image readback use the upstream CPU
renderer or the host's own GPU readback.

For flat window or canvas presentation, use `texture_render::select_surface_alpha`
to choose the surface compositor mode and matching pixel representation, then
`TextureBlitter` to copy or convert the already-rendered texture. The host
provides any platform-specific fallback alpha representation; the shader,
pipeline and cached binding are shared. Source and target have equal extents,
and the pass neither blends nor resamples.
