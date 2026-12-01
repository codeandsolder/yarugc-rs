# Yarugc engine

The shared runtime for GPU-first simulation and presentation. The native CPU coordinator admits bounded, reprioritizable terrain, scatter, prediction, causal and replay work to a single worker pool. No GUI or platform window dependency is required. Browser scheduling will use an explicit browser execution strategy rather than spawning native threads.

The GPU lane admits at most one optional bounded submission after foreground completion, preserving resource lifetimes through queue receipts. Scene attachments share explicit render configuration, resolving multisampling directly to the chosen target. Both are usable on native and browser WebGPU.

Terrain field evaluation, paired regional mesh refinement, exact cut topology, slot ownership, seam welding, scratch regeneration and GPU arena forks share the same native/WebGPU implementation. Only asynchronous cube-sphere residency scheduling depends on native CPU workers.
