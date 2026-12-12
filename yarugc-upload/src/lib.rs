// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Central host-to-GPU upload boundary, shared by the engine and UI.
//!
//! Counts supplied host bytes, not measured `PCIe` traffic or GPU execution.
//! Recorded staging counts the host allocation even if its recording is
//! abandoned. GPU-to-GPU copies and zero-only allocations are not uploads.

use std::{collections::BTreeMap, panic::Location, sync::Mutex};
use wgpu::util::{BufferInitDescriptor, DeviceExt, TextureDataOrder};

/// Checked format-derived upload and readback layouts.
pub mod texture;

/// Shared adapter selection and device capability negotiation.
pub mod device;

/// Device-incarnation failure observation for all hosts.
pub mod device_health;

/// Portable GPU surface acquisition and deferred swapchain configuration.
pub mod swapchain;

/// Submit GPU commands without publishing host-side state after native rejection.
///
/// WebGPU does not expose a submission index; its asynchronous validation is
/// reported through the device error mechanism instead.
///
/// # Errors
/// Returns an error when a backend supporting submission indices rejects the commands.
pub fn submit_commands(
    queue: &wgpu::Queue,
    commands: impl IntoIterator<Item = wgpu::CommandBuffer>,
) -> std::io::Result<Option<wgpu::SubmissionIndex>> {
    let index = queue.submit(commands);
    if index.is_some() {
        return Ok(index);
    }
    #[cfg(all(target_arch = "wasm32", not(target_os = "emscripten")))]
    if queue.as_webgpu().is_some() {
        return Ok(None);
    }
    Err(std::io::Error::other("GPU queue rejected commands"))
}

mod init;
pub use init::init_from_chunks;
mod lease;
pub use lease::{HostWriteLease, LeasePlacement, PublishedLease, WriteRing};

/// How the host payload becomes available to the GPU.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum UploadKind {
    /// Buffer initialized at creation.
    Initialize,
    /// Immediate queue buffer update.
    QueueBuffer,
    /// Immediate queue texture update.
    QueueTexture,
    /// Complete texture initialization, including mipmaps.
    InitializeTexture,
    /// Host staging payload for a recorded GPU copy.
    RecordedBuffer,
    /// Published mapped primary buffer.
    MappedShared,
    /// Published mapped staging buffer.
    MappedStaging,
}

impl UploadKind {
    /// Compact name for diagnostics.
    #[must_use = "Display the upload path"]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Initialize => "init",
            Self::QueueBuffer => "queue-buffer",
            Self::QueueTexture => "queue-texture",
            Self::InitializeTexture => "init-texture",
            Self::RecordedBuffer => "recorded",
            Self::MappedShared => "shared-map",
            Self::MappedStaging => "staging-map",
        }
    }
}

/// Static call site and upload path; dynamic resource labels do not create keys.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct UploadSource {
    /// Rust source file.
    pub file: &'static str,
    /// Source line.
    pub line: u32,
    /// Source column, to distinguish multiple calls on one line.
    pub column: u32,
    /// Upload path.
    pub kind: UploadKind,
}

impl UploadSource {
    /// Build a key from the original caller of a shared upload helper.
    #[must_use = "Attribute the upload to the producer"]
    pub const fn at(location: &'static Location<'static>, kind: UploadKind) -> Self {
        Self {
            file: location.file(),
            line: location.line(),
            column: location.column(),
            kind,
        }
    }
}

/// Monotonic totals for one source.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UploadCount {
    /// Number of nonempty payloads handed to wgpu.
    pub calls: u64,
    /// Supplied host payload bytes (excludes implicit allocation padding).
    pub bytes: u64,
}

impl UploadCount {
    /// Difference between two cumulative samples.
    #[must_use = "Use traffic during the sampling interval"]
    pub const fn since(self, before: Self) -> Self {
        Self {
            calls: self.calls.saturating_sub(before.calls),
            bytes: self.bytes.saturating_sub(before.bytes),
        }
    }
}

/// Process-wide monotonic upload totals by static source location.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UploadSnapshot {
    /// Totals by producer.
    pub sources: BTreeMap<UploadSource, UploadCount>,
}

impl UploadSnapshot {
    /// Sum all producers without double-counting intermediate copies.
    #[must_use = "Display total supplied host traffic"]
    pub fn total(&self) -> UploadCount {
        self.sources
            .values()
            .fold(UploadCount::default(), |mut sum, count| {
                sum.calls = sum.calls.saturating_add(count.calls);
                sum.bytes = sum.bytes.saturating_add(count.bytes);
                sum
            })
    }

    /// Compute the traffic since a previous sample.
    #[must_use = "Display the traffic for the sampling interval"]
    pub fn since(&self, before: &Self) -> Self {
        Self {
            sources: self
                .sources
                .iter()
                .filter_map(|(&source, &count)| {
                    let delta =
                        count.since(before.sources.get(&source).copied().unwrap_or_default());
                    (delta.calls != 0).then_some((source, delta))
                })
                .collect(),
        }
    }
}

static COUNTS: Mutex<BTreeMap<UploadSource, UploadCount>> = Mutex::new(BTreeMap::new());

/// Read the cumulative accounting without resetting another viewer's counters.
#[must_use = "Retain a snapshot for interval accounting"]
pub fn snapshot() -> UploadSnapshot {
    UploadSnapshot {
        sources: COUNTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    }
}

/// Account for a successful direct mapped write or custom upload implementation.
/// Call once per published payload, not per chunk or per GPU-to-GPU copy.
pub fn record(source: UploadSource, bytes: u64, label: Option<&str>) {
    if bytes == 0 {
        return;
    }
    {
        let mut counts = COUNTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = counts.entry(source).or_default();
        count.calls = count.calls.saturating_add(1);
        count.bytes = count.bytes.saturating_add(bytes);
        drop(counts);
    }
    tracing::trace!(target: "yarugc::gpu_upload", source = source.file, line = source.line, column = source.column, path = source.kind.name(), bytes, label = label.unwrap_or(""), "GPU host upload");
}

/// Initialize a buffer with explicit producer attribution (also used for staging).
/// # Errors
/// Invalid extent/usage or unavailable mapped GPU storage.
pub fn initialize_at(
    device: &wgpu::Device,
    descriptor: &BufferInitDescriptor<'_>,
    source: UploadSource,
) -> std::io::Result<wgpu::Buffer> {
    init::initialize_chunks_at(
        device,
        descriptor.label,
        descriptor.usage,
        descriptor.contents.len(),
        std::iter::once(descriptor.contents),
        source,
    )
}

/// Encode a host-to-buffer copy inside the caller's command recording.
///
/// Unlike a queue write, this cannot overwrite an earlier pass's inputs.
/// Counts the host staging bytes even if the commands are later discarded.
/// # Errors
/// Invalid destination range or unavailable mapped staging storage.
#[track_caller]
pub fn record_buffer(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    destination: &wgpu::Buffer,
    offset: u64,
    data: &[u8],
) -> std::io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    PreparedBufferCopy::new(
        device,
        destination,
        offset,
        data,
        UploadSource::at(Location::caller(), UploadKind::RecordedBuffer),
    )?
    .encode(encoder);
    Ok(())
}

/// A checked, initialized staging copy. Prepare before reserving recording
/// hazards, then encode without another fallible allocation.
#[derive(Debug)]
pub struct PreparedBufferCopy<'a> {
    staging: wgpu::Buffer,
    destination: &'a wgpu::Buffer,
    offset: u64,
    size: u64,
}

impl<'a> PreparedBufferCopy<'a> {
    /// Allocate the staging payload without altering the destination.
    /// # Errors
    /// Empty or invalid copy range, usage or unavailable mapped storage.
    pub fn new(
        device: &wgpu::Device,
        destination: &'a wgpu::Buffer,
        offset: u64,
        data: &[u8],
        source: UploadSource,
    ) -> std::io::Result<Self> {
        let size = u64::try_from(data.len()).map_err(std::io::Error::other)?;
        if size == 0
            || !size.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
            || !offset.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
            || offset
                .checked_add(size)
                .is_none_or(|end| end > destination.size())
            || !destination.usage().contains(wgpu::BufferUsages::COPY_DST)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid GPU upload destination",
            ));
        }
        let staging = initialize_at(
            device,
            &BufferInitDescriptor {
                label: Some("recorded host upload"),
                contents: data,
                usage: wgpu::BufferUsages::COPY_SRC,
            },
            source,
        )?;
        Ok(Self {
            staging,
            destination,
            offset,
            size,
        })
    }

    /// Whether this copy initializes the entire destination allocation.
    #[must_use = "Choose the correct tracked storage access"]
    pub fn replaces_destination(&self) -> bool {
        self.offset == 0 && self.size == self.destination.size()
    }

    /// Consume the checked staging payload in the caller's recording.
    pub fn encode(self, encoder: &mut wgpu::CommandEncoder) {
        encoder.copy_buffer_to_buffer(&self.staging, 0, self.destination, self.offset, self.size);
    }
}

/// Initialized resources on an existing device. Names deliberately differ from
/// raw wgpu APIs, so uninstrumented calls can be audited mechanically.
pub trait DeviceUploadExt {
    /// Initialize buffer contents and attribute bytes to the caller.
    /// # Errors
    /// Invalid extent/usage or unavailable mapped GPU storage.
    #[track_caller]
    fn init_buffer(&self, descriptor: &BufferInitDescriptor<'_>) -> std::io::Result<wgpu::Buffer>;

    /// Initialize a complete texture, including mipmaps.
    #[track_caller]
    fn init_texture(
        &self,
        queue: &wgpu::Queue,
        descriptor: &wgpu::TextureDescriptor<'_>,
        order: TextureDataOrder,
        data: &[u8],
    ) -> wgpu::Texture;
}

impl DeviceUploadExt for wgpu::Device {
    fn init_buffer(&self, descriptor: &BufferInitDescriptor<'_>) -> std::io::Result<wgpu::Buffer> {
        initialize_at(
            self,
            descriptor,
            UploadSource::at(Location::caller(), UploadKind::Initialize),
        )
    }

    fn init_texture(
        &self,
        queue: &wgpu::Queue,
        descriptor: &wgpu::TextureDescriptor<'_>,
        order: TextureDataOrder,
        data: &[u8],
    ) -> wgpu::Texture {
        let texture = DeviceExt::create_texture_with_data(self, queue, descriptor, order, data);
        record(
            UploadSource::at(Location::caller(), UploadKind::InitializeTexture),
            data.len() as u64,
            descriptor.label,
        );
        texture
    }
}

/// Queue a buffer update with explicit source attribution.
pub fn write_buffer_at(
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    offset: u64,
    data: &[u8],
    source: UploadSource,
    label: Option<&str>,
) {
    queue.write_buffer(buffer, offset, data);
    record(source, data.len() as u64, label);
}

/// Immediate queue uploads. These retain wgpu's queue ordering semantics;
/// use a recorded staging copy for mutable contents with pending readers.
pub trait QueueUploadExt {
    /// Queue a buffer payload and count its supplied bytes.
    #[track_caller]
    fn upload_buffer(&self, buffer: &wgpu::Buffer, offset: u64, data: &[u8]);

    /// Queue a texture payload and count its supplied bytes, including any
    /// host row padding. This is not a measurement of bus traffic.
    /// # Errors
    /// Rejects invalid region, format, usage or source extent.
    #[track_caller]
    fn upload_texture(
        &self,
        texture: wgpu::TexelCopyTextureInfo<'_>,
        data: &[u8],
        layout: wgpu::TexelCopyBufferLayout,
        size: wgpu::Extent3d,
    ) -> std::io::Result<()>;
}

impl QueueUploadExt for wgpu::Queue {
    fn upload_buffer(&self, buffer: &wgpu::Buffer, offset: u64, data: &[u8]) {
        write_buffer_at(
            self,
            buffer,
            offset,
            data,
            UploadSource::at(Location::caller(), UploadKind::QueueBuffer),
            None,
        );
    }

    fn upload_texture(
        &self,
        texture: wgpu::TexelCopyTextureInfo<'_>,
        data: &[u8],
        layout: wgpu::TexelCopyBufferLayout,
        size: wgpu::Extent3d,
    ) -> std::io::Result<()> {
        texture::TextureRegion::new(texture, size)?.write(self, data, layout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_keep_independent_source_and_interval_totals() {
        let a = UploadSource::at(Location::caller(), UploadKind::QueueBuffer);
        let b = UploadSource::at(Location::caller(), UploadKind::RecordedBuffer);
        let before = snapshot();
        record(a, 16, Some("first"));
        record(a, 24, Some("different dynamic label"));
        record(b, 80, None);
        record(b, 0, None);
        let after = snapshot();
        let delta = after.since(&before);
        assert_eq!(
            delta.sources[&a],
            UploadCount {
                calls: 2,
                bytes: 40
            }
        );
        assert_eq!(
            delta.sources[&b],
            UploadCount {
                calls: 1,
                bytes: 80
            }
        );
        assert_eq!(after.since(&after).total(), UploadCount::default());
        assert_eq!(snapshot().sources[&a], after.sources[&a]);
    }
}
