# GPU upload boundary

All host data entering a YARUGC-owned GPU allocation passes through this
workspace crate. The engine and UI re-export the same implementation.

- Use `DeviceUploadExt::init_buffer` or `init_texture` for initialization.
- Use `QueueUploadExt::upload_buffer` or `upload_texture` for deliberately
  immediate queue updates, ordered before the next submission.
- Use `record_buffer` for pass-local updates that must stay in the encoder.
  Engine `Recording::upload_storage` additionally validates resource hazards.
- Use `init_from_chunks` for discontiguous data and `WriteRing` for bounded
  mapped producers. Neither requires concatenating a host shadow.

Accounting keys use the static source file, line, column and upload path.
Each nonempty payload increments the source's byte and call totals and emits
a `tracing` event (target `yarugc::gpu_upload`, level TRACE). Resource labels
are attached to events where available. Snapshots are cumulative; each viewer
can derive its own interval without clearing shared counters.

Bytes are host payload bytes, not measured bus traffic. Buffer initialization
and mapped publication exclude implicit padding; texture input includes
supplied row padding. Recorded staging counts even if abandoned because host
data has already been copied. GPU-to-GPU copies, zero allocation and readback
are excluded. Third-party renderer/driver internals are not intercepted.
