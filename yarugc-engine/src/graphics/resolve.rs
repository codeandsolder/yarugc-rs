// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use super::{GraphicsSettings, Reconstruction};
use crate::gpu_work::{RecordedValue, Recording, TrackedStorage};

/// Configurable temporal history rejection and accumulation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TemporalTuning {
    /// Maximum previous-frame contribution (zero disables accumulation).
    pub history_weight: f32,
    /// Relative previous-view linear-depth tolerance.
    pub depth_relative_tolerance: f32,
    /// Absolute depth tolerance in the scene's linear-depth units.
    pub depth_absolute_tolerance: f32,
}

impl Default for TemporalTuning {
    fn default() -> Self {
        Self {
            history_weight: 0.9,
            depth_relative_tolerance: 0.01,
            depth_absolute_tolerance: 0.0,
        }
    }
}

/// Invalid reconstruction configuration.
#[derive(Debug, thiserror::Error)]
pub enum ReconstructionError {
    /// Scene or output extent is empty, unsupported, or inconsistent with the mode.
    #[error("invalid reconstruction extent or scale")]
    InvalidExtent,
    /// Temporal settings require single-sample color and valid tuning.
    #[error("invalid temporal reconstruction settings")]
    InvalidTemporalSettings,
    /// A previous resolve has not been submitted or discarded.
    #[error("previous reconstruction is still recording")]
    RecordingInProgress,
    /// No resolved image is available in this recording or on the queue.
    #[error("no resolved output available")]
    NoOutput,
    /// A frame parameter upload could not be recorded.
    #[error(transparent)]
    Upload(#[from] std::io::Error),
}

#[derive(Debug)]
struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl Target {
    fn new(
        device: &wgpu::Device,
        label: &'static str,
        size: [u32; 2],
        format: wgpu::TextureFormat,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self { texture, view }
    }
}

// Exact host/WGSL uniform layout: integer dimensions, subpixel jitter and
// four temporal coefficients. The shader converts dimensions only for UV math.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ResolveParams {
    output: [u32; 2],
    jitter: [f32; 2],
    temporal: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
struct ResolvedFrame<M> {
    index: usize,
    next_jitter: u32,
    epoch: u64,
    metadata: M,
}

#[derive(Debug)]
struct Resolve<M> {
    pipeline: wgpu::RenderPipeline,
    params: TrackedStorage,
    bindings: Vec<wgpu::BindGroup>,
    color: Vec<Target>,
    depth: Vec<Target>,
    motion: Option<Target>,
    frame: RecordedValue<Option<ResolvedFrame<M>>>,
    epoch: u64,
}

impl<M: Copy> Resolve<M> {
    fn history(&self) -> Option<ResolvedFrame<M>> {
        self.motion.as_ref()?;
        self.frame
            .available(None)
            .ok()
            .flatten()
            .filter(|frame| frame.epoch == self.epoch)
    }
}

/// Linear HDR color format of the scene and resolved output.
pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Unfilterable full-precision reprojection metadata.
pub const MOTION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
/// Positive linear depth in output-resolution temporal history.
pub const HISTORY_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

/// Persistent, host-device scene reconstruction prior to UI composition.
///
/// Native mode has no reconstruction pass. SSAA performs a true area-weighted
/// resolve. Temporal modes use the same jittered, motion-compensated resolve
/// with per-tap depth rejection and neighborhood clipping, with output-size
/// history. This is an independent temporal reconstruction, not AMD FSR or
/// frame generation. The host supplies the scene's reprojection information.
///
/// Render HDR linear color into [`Self::scene_color`] using ordinary scene
/// attachments (resolve MSAA to it if enabled). For temporal modes, render
/// [`Self::motion`] alongside it as a second single-sample color target:
/// XY = previous minus current **unjittered** UV (top-left origin), Z = the
/// surface's expected previous-view positive linear depth, W = its current
/// positive linear depth, in consistent units. Set Z to zero for disoccluded,
/// newly spawned, transparent/reactive or otherwise invalid history. Clear the
/// entire metadata target every frame. Apply [`Self::jitter_pixels`] to the
/// scene projection, in internal-pixel units (positive right/down). Do not
/// jitter the UI, motion coordinates, or projection used for input picking.
///
/// Encode once per rendered frame, then submit before calling encode again.
/// The host metadata, history image index and jitter advance together only
/// on submission. Abandoned recordings retain the prior submitted history.
/// Reallocate on extent/format/mode changes; invalidate history on camera cuts,
/// origin discontinuities or other events that invalidate reprojection.
#[derive(Debug)]
pub struct FrameReconstruction<M: Copy = ()> {
    scene: Target,
    resolve: Option<Resolve<M>>,
    source: [u32; 2],
    output: [u32; 2],
    tuning: TemporalTuning,
}

impl<M: Copy> FrameReconstruction<M> {
    /// Allocate persistent reconstruction resources on the host's device.
    ///
    /// The caller must select supported format capabilities and scene sample
    /// counts (see [`super::GraphicsCapabilities::from_adapter`]).
    ///
    /// # Errors
    /// Invalid extents/scales, sample counts for temporal mode or tuning.
    pub fn new(
        device: &wgpu::Device,
        output: [u32; 2],
        settings: GraphicsSettings,
        tuning: TemporalTuning,
    ) -> Result<Self, ReconstructionError> {
        Self::with_format(device, output, settings, tuning, COLOR_FORMAT)
    }

    /// Reconstruct an existing host scene color format. Sampling and render
    /// writes use the format's normal linear/sRGB conversion.
    ///
    /// # Errors
    /// Invalid extent or temporal settings.
    pub fn with_format(
        device: &wgpu::Device,
        output: [u32; 2],
        settings: GraphicsSettings,
        tuning: TemporalTuning,
        format: wgpu::TextureFormat,
    ) -> Result<Self, ReconstructionError> {
        let limit = device.limits().max_texture_dimension_2d;
        let source = settings
            .scene_extent(output, limit)
            .filter(|_| output.iter().all(|&n| n <= limit))
            .ok_or(ReconstructionError::InvalidExtent)?;
        let temporal = settings.reconstruction.is_temporal();
        if temporal
            && (settings.samples != 1
                || !(0.0..=1.0).contains(&tuning.history_weight)
                || !tuning.depth_relative_tolerance.is_finite()
                || tuning.depth_relative_tolerance < 0.0
                || !tuning.depth_absolute_tolerance.is_finite()
                || tuning.depth_absolute_tolerance < 0.0)
        {
            return Err(ReconstructionError::InvalidTemporalSettings);
        }
        let scene = Target::new(device, "scene color", source, format);
        let resolve = (settings.reconstruction != Reconstruction::Native)
            .then(|| Resolve::new(device, &scene, source, output, temporal, format));
        Ok(Self {
            scene,
            resolve,
            source,
            output,
            tuning,
        })
    }

    /// Internal render extent. Use for scene attachments and viewport.
    #[must_use = "Allocate attachments at the calculated scene extent."]
    pub const fn scene_extent(&self) -> [u32; 2] {
        self.source
    }

    /// Output extent; UI should always use this resolution.
    #[must_use = "Use the actual reconstructed output extent."]
    pub const fn output_extent(&self) -> [u32; 2] {
        self.output
    }

    /// Single-sample scene target (MSAA resolves here).
    #[must_use = "Render the scene to this attachment."]
    pub const fn scene_color(&self) -> &wgpu::TextureView {
        &self.scene.view
    }

    /// Temporal motion/depth metadata target, if required by the active mode.
    #[must_use = "Write metadata when the selected mode requires it."]
    pub fn motion(&self) -> Option<&wgpu::TextureView> {
        Some(&self.resolve.as_ref()?.motion.as_ref()?.view)
    }

    /// Subpixel raster jitter in internal pixels, positive right/down.
    #[must_use = "Apply the offset to the raster projection."]
    pub fn jitter_pixels(&self) -> [f32; 2] {
        self.resolve
            .as_ref()
            .filter(|r| r.motion.is_some())
            .map_or([0.0; 2], |r| {
                jitter(r.history().map_or(0, |frame| frame.next_jitter))
            })
    }

    /// Host metadata belonging to the usable submitted temporal image.
    /// No other frame may use a still-recording resolve as history.
    #[must_use = "Use the metadata from the actual submitted temporal image"]
    pub fn history(&self) -> Option<M> {
        self.resolve.as_ref()?.history().map(|frame| frame.metadata)
    }

    /// Invalidate temporal accumulation and restart the jitter sequence.
    /// A pending image can still be presented by its owner, but cannot seed
    /// history after this invalidation.
    pub const fn invalidate_history(&mut self) {
        if let Some(resolve) = &mut self.resolve {
            resolve.epoch = resolve.epoch.wrapping_add(1);
        }
    }

    /// Resolve the scene into a linear HDR output texture on the GPU.
    /// No copy or draw is needed in native mode.
    /// The returned view is valid within the recording or after submission.
    ///
    /// # Errors
    /// Rejects overlapping reconstruction recordings.
    pub fn encode<'a>(
        &'a mut self,
        device: &wgpu::Device,
        encoder: &mut Recording,
        metadata: M,
    ) -> Result<&'a wgpu::TextureView, ReconstructionError> {
        let jitter = self.jitter_pixels();
        let Some(resolve) = &mut self.resolve else {
            return Ok(&self.scene.view);
        };
        let prior = resolve
            .frame
            .available(None)
            .map_err(|_| ReconstructionError::RecordingInProgress)?;
        let temporal = resolve.motion.is_some();
        let index = if temporal {
            prior.map_or(0, |frame| frame.index ^ 1)
        } else {
            0
        };
        let history = prior.filter(|frame| temporal && frame.epoch == resolve.epoch);
        let history_available = history.is_some();
        let params = ResolveParams {
            output: self.output,
            jitter,
            temporal: [
                self.tuning.history_weight,
                self.tuning.depth_relative_tolerance,
                self.tuning.depth_absolute_tolerance,
                f32::from(u8::from(history_available)),
            ],
        };
        encoder.upload_storage(device, &resolve.params, 0, bytemuck::bytes_of(&params))?;
        let attachment = |view| wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        };
        let color = &resolve.color[index].view;
        let attachments = [
            Some(attachment(color)),
            temporal.then(|| attachment(&resolve.depth[index].view)),
        ];
        {
            let mut pass = encoder
                .encoder()
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene reconstruction"),
                    color_attachments: &attachments[..if temporal { 2 } else { 1 }],
                    ..Default::default()
                });
            pass.set_pipeline(&resolve.pipeline);
            pass.set_bind_group(0, &resolve.bindings[index], &[]);
            pass.draw(0..3, 0..1);
        }
        resolve.frame.record(
            encoder.submission(),
            Some(ResolvedFrame {
                index,
                next_jitter: (history.map_or(0, |frame| frame.next_jitter) + 1) % JITTER_PERIOD,
                epoch: resolve.epoch,
                metadata,
            }),
        );
        Ok(color)
    }

    /// Views of every output image, in the same order as `output_index()`.
    pub fn output_views(&self) -> impl Iterator<Item = &wgpu::TextureView> {
        let colors = self
            .resolve
            .as_ref()
            .map_or(&[][..], |r| r.color.as_slice());
        std::iter::once(&self.scene.view)
            .filter(move |_| colors.is_empty())
            .chain(colors.iter().map(|target| &target.view))
    }

    /// Index of the output available to this recording, or the submitted
    /// output when no recording is supplied.
    /// # Errors
    /// Rejects missing output and unrelated pending resolves.
    pub fn output_index(
        &self,
        recording: Option<&Recording>,
    ) -> Result<usize, ReconstructionError> {
        let Some(resolve) = &self.resolve else {
            return Ok(0);
        };
        resolve
            .frame
            .available(recording.map(Recording::submission))
            .map_err(|_| ReconstructionError::RecordingInProgress)?
            .map(|frame| frame.index)
            .ok_or(ReconstructionError::NoOutput)
    }

    /// Scene texture, for external producers and GPU transfers.
    #[must_use = "Use the scene texture for host rendering or copying."]
    pub const fn scene_texture(&self) -> &wgpu::Texture {
        &self.scene.texture
    }

    /// Output texture available to this recording, or the submitted output
    /// when no recording is supplied. Native mode aliases scene color.
    /// # Errors
    /// Rejects missing output and unrelated pending resolves.
    pub fn output_texture(
        &self,
        recording: Option<&Recording>,
    ) -> Result<&wgpu::Texture, ReconstructionError> {
        let index = self.output_index(recording)?;
        Ok(self
            .resolve
            .as_ref()
            .map_or(&self.scene.texture, |r| &r.color[index].texture))
    }
}

const JITTER_PERIOD: u32 = 16;

fn jitter(frame: u32) -> [f32; 2] {
    fn radical_inverse(mut n: u32, base: u16) -> f32 {
        let mut value = 0.0;
        let mut factor = 1.0 / f32::from(base);
        while n > 0 {
            let digit = u16::try_from(n % u32::from(base)).unwrap_or_default();
            value = f32::from(digit).mul_add(factor, value);
            factor /= f32::from(base);
            n /= u32::from(base);
        }
        value
    }
    [
        radical_inverse(frame + 1, 2) - 0.5,
        radical_inverse(frame + 1, 3) - 0.5,
    ]
}

fn resolve_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    temporal: bool,
) -> (wgpu::BindGroupLayout, wgpu::RenderPipeline) {
    let count = if temporal { 2 } else { 1 };
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene reconstruction shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("resolve.wgsl").into()),
    });
    let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let entries = [
        texture_entry(0),
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(32),
            },
            count: None,
        },
        texture_entry(2),
        texture_entry(3),
        texture_entry(4),
    ];
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene reconstruction layout"),
        entries: &entries[..if temporal { 5 } else { 2 }],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene reconstruction pipeline layout"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let target = |format| {
        Some(wgpu::ColorTargetState {
            format,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        })
    };
    let targets = [target(format), target(HISTORY_DEPTH_FORMAT)];
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene reconstruction pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some(if temporal { "temporal" } else { "ssaa" }),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &targets[..count],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    (layout, pipeline)
}

impl<M: Copy> Resolve<M> {
    fn new(
        device: &wgpu::Device,
        scene: &Target,
        source: [u32; 2],
        output: [u32; 2],
        temporal: bool,
        format: wgpu::TextureFormat,
    ) -> Self {
        let count = if temporal { 2 } else { 1 };
        let color = (0..count)
            .map(|_| Target::new(device, "reconstructed scene", output, format))
            .collect::<Vec<_>>();
        let depth = (0..if temporal { 2 } else { 0 })
            .map(|_| {
                Target::new(
                    device,
                    "temporal history depth",
                    output,
                    HISTORY_DEPTH_FORMAT,
                )
            })
            .collect::<Vec<_>>();
        let motion = temporal
            .then(|| Target::new(device, "scene reprojection metadata", source, MOTION_FORMAT));
        let params = TrackedStorage::from_data(
            device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("scene reconstruction parameters"),
                contents: bytemuck::bytes_of(&<ResolveParams as bytemuck::Zeroable>::zeroed()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            },
        );
        let (layout, pipeline) = resolve_pipeline(device, format, temporal);
        let texture_binding = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        let bindings = (0..count)
            .map(|index| {
                let mut entries = vec![
                    texture_binding(0, &scene.view),
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: params.buffer().as_entire_binding(),
                    },
                ];
                if let Some(motion) = &motion {
                    let previous = index ^ 1;
                    entries.extend([
                        texture_binding(2, &motion.view),
                        texture_binding(3, &color[previous].view),
                        texture_binding(4, &depth[previous].view),
                    ]);
                }
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("scene reconstruction bindings"),
                    layout: &layout,
                    entries: &entries,
                })
            })
            .collect();
        Self {
            pipeline,
            params,
            bindings,
            color,
            depth,
            motion,
            frame: RecordedValue::new(None),
            epoch: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_distinct_jitter() {
        let samples: Vec<_> = (0..JITTER_PERIOD).map(jitter).collect();
        for (i, sample) in samples.iter().enumerate() {
            assert!(
                sample.iter().all(|&v| (-0.5..0.5).contains(&v)),
                "jitter outside one pixel"
            );
            assert!(!samples[..i].contains(sample), "duplicate jitter");
        }
    }
}
