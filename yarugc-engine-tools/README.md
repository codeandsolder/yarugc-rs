# Yarugc engine diagnostics

Native Vulkan terrain and mesh-contact regression and measurement executables, moved from Proland with their implementation.

Run `cargo run -p yarugc-engine-tools --bin gpu_terrain` or `cargo run -p yarugc-engine-tools --bin mesh_contacts`.

Compare compact presentation captures with the former full-body GPU copy using `cargo run -p yarugc-engine-tools --bin presentation_capture --profile ci`. The benchmark requires Vulkan encoder timestamp support, warms both paths, alternates their order, and reports median, minimum and maximum GPU microseconds per capture. It measures isolated capture, not total frame latency.
