// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

use wgpu::util::DeviceExt;

use super::{GraphicsSettings, Reconstruction};
use crate::gpu_work::{Recording, SubmissionStamp, SubmissionState};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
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

#[derive(Debug)]
struct Resolve {
    pipeline: wgpu::RenderPipeline,
    params: wgpu::Buffer,
    bindings: Vec<wgpu::BindGroup>,
    color: Vec<Target>,
    depth: Vec<Target>,
    motion: Option<Target>,
    next: usize,
    valid: bool,
    frame: u32,
    pending: Option<SubmissionStamp>,
}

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
/// Reallocate on extent/format/mode changes; invalidate history on camera cuts,
/// origin discontinuities or other events that invalidate reprojection.
#[derive(Debug)]
pub struct FrameReconstruction {
    scene: Target,
    resolve: Option<Resolve>,
    source: [u32; 2],
    output: [u32; 2],
    tuning: TemporalTuning,
}

impl FrameReconstruction {
    /// Linear HDR color format of the scene and resolved output.
    pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
    /// Unfilterable full-precision reprojection metadata.
    pub const MOTION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
    /// Positive linear depth in output-resolution temporal history.
    pub const HISTORY_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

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
        Self::with_format(device, output, settings, tuning, Self::COLOR_FORMAT)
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
                jitter(if self.history_available() { r.frame } else { 0 })
            })
    }

    /// Whether the previous temporal output is available to this frame.
    #[must_use = "Use matching submitted camera metadata for history reprojection"]
    pub fn history_available(&self) -> bool {
        self.resolve.as_ref().is_some_and(|r| {
            r.valid
                && r.pending
                    .as_ref()
                    .is_some_and(SubmissionStamp::is_submitted)
        })
    }

    /// Invalidate all temporal accumulation, including the jitter sequence.
    pub const fn invalidate_history(&mut self) {
        if let Some(resolve) = &mut self.resolve {
            resolve.valid = false;
            resolve.frame = 0;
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
        queue: &wgpu::Queue,
        encoder: &mut Recording,
    ) -> Result<&'a wgpu::TextureView, ReconstructionError> {
        let jitter = self.jitter_pixels();
        let history_available = self.history_available();
        let Some(resolve) = &mut self.resolve else {
            return Ok(&self.scene.view);
        };
        if resolve
            .pending
            .as_ref()
            .is_some_and(|s| s.state() == SubmissionState::Recording)
        {
            return Err(ReconstructionError::RecordingInProgress);
        }
        let index = resolve.next;
        let temporal = resolve.motion.is_some();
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
        queue.write_buffer(&resolve.params, 0, bytemuck::bytes_of(&params));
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
        if temporal {
            resolve.valid = true;
            resolve.frame = (if history_available { resolve.frame } else { 0 } + 1) % JITTER_PERIOD;
            resolve.next ^= 1;
        }
        resolve.pending = Some(encoder.submission().stamp());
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

    /// Index of the most recently resolved image.
    #[must_use = "Select the completed output binding."]
    pub fn output_index(&self) -> usize {
        self.resolve
            .as_ref()
            .map_or(0, |r| if r.motion.is_some() { r.next ^ 1 } else { 0 })
    }

    /// Scene texture, for external producers and GPU transfers.
    #[must_use = "Use the scene texture for host rendering or copying."]
    pub const fn scene_texture(&self) -> &wgpu::Texture {
        &self.scene.texture
    }

    /// Most recently resolved output texture (native mode aliases scene color).
    /// Call only after a frame has been encoded.
    #[must_use = "Present or read back the completed output."]
    pub fn output_texture(&self) -> &wgpu::Texture {
        self.resolve.as_ref().map_or(&self.scene.texture, |r| {
            &r.color[if r.motion.is_some() { r.next ^ 1 } else { 0 }].texture
        })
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
    let targets = [
        target(format),
        target(FrameReconstruction::HISTORY_DEPTH_FORMAT),
    ];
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

impl Resolve {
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
                    FrameReconstruction::HISTORY_DEPTH_FORMAT,
                )
            })
            .collect::<Vec<_>>();
        let motion = temporal.then(|| {
            Target::new(
                device,
                "scene reprojection metadata",
                source,
                FrameReconstruction::MOTION_FORMAT,
            )
        });
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("scene reconstruction parameters"),
            contents: bytemuck::bytes_of(&<ResolveParams as bytemuck::Zeroable>::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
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
                        resource: params.as_entire_binding(),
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
            next: 0,
            valid: false,
            frame: 0,
            pending: None,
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
