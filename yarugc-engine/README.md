# Yarugc engine

The shared runtime for GPU-first simulation and presentation. The native CPU coordinator admits bounded, reprioritizable terrain, scatter, prediction, causal and replay work to a single worker pool. No GUI or platform window dependency is required. Browser scheduling will use an explicit browser execution strategy rather than spawning native threads.

The GPU lane admits at most one optional bounded submission after foreground completion, preserving resource lifetimes through queue receipts. Scene attachments share explicit render configuration, resolving multisampling directly to the chosen target. Both are usable on native and browser WebGPU.

Terrain field evaluation, paired regional mesh refinement, exact cut topology, slot ownership, seam welding, scratch regeneration and GPU arena forks share the same native/WebGPU implementation. Only asynchronous cube-sphere residency scheduling depends on native CPU workers.

## Vegetation

The optional `vegetation-gpu` module owns dense candidate residency, GPU
visibility classification, indirect drawing, instanced materials, impostor
atlases, wind and procedural module rendering. Proland remains the pure
source of deterministic placement, terrain and foliage geometry. The engine
does not delegate resource lifetime or GPU scheduling to that library.

See [GPU vegetation](docs/vegetation/gpu.md),
[impostor rendering](docs/vegetation/impostors.md) and
[procedural foliage modules](docs/vegetation/foliage-module-renderer.md).
The native compaction and rendering probes belong to `yarugc-engine-tools`.

## Inspection comparison

`inspection::ComparisonScene` owns resident triangle streams, exact physical
panel partitions, reconstruction resources, temporal history and revocable
GPU group-ID picking. Native and browser hosts supply the target and
`Recording`; publish a `RecordedComparison` only after successful submission
and presentation. The scene does not depend on a window or event loop.
`ComparisonLayout` and the orthographic camera also compute the same
screen-space projection used by the renderer for LOD selection.
