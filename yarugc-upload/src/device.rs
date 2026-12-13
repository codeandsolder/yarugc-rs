// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared adapter and device negotiation; applications supply workload policy.

use anyhow::{Result, ensure};

/// The complete feature group needed for encoder-level GPU timestamps.
pub const ENCODER_TIMESTAMPS: wgpu::Features =
    wgpu::Features::TIMESTAMP_QUERY.union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);

/// How to expand explicitly required device limits after validating minima.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LimitPolicy {
    /// Request exactly the limits in the descriptor.
    #[default]
    Required,
    /// Use the full buffer and storage-binding capacity of the adapter.
    BufferCapacity,
    /// Use all limits supported by the selected adapter.
    Adapter,
}

/// A coherent GPU capability.
///
/// Its required feature group, minimum limits and optional adapter-class
/// restriction are evaluated together.
/// A supported capability may additionally enable independent extensions.
#[derive(Clone, Debug)]
pub struct Capability {
    features: wgpu::Features,
    extensions: wgpu::Features,
    minimum_limits: Option<wgpu::Limits>,
    device_type: Option<wgpu::DeviceType>,
}

impl Capability {
    /// An indivisible feature group without extra limit or adapter requirements.
    #[must_use = "Include the resulting capability in a device request."]
    pub const fn new(features: wgpu::Features) -> Self {
        Self {
            features,
            extensions: wgpu::Features::empty(),
            minimum_limits: None,
            device_type: None,
        }
    }

    /// Require the supplied minima only when enabling this capability.
    #[must_use = "Include the resulting capability in a device request."]
    pub const fn with_minimum_limits(mut self, limits: wgpu::Limits) -> Self {
        self.minimum_limits = Some(limits);
        self
    }

    /// Restrict this optimization to a physical adapter class.
    #[must_use = "Include the resulting capability in a device request."]
    pub const fn on_device_type(mut self, device_type: wgpu::DeviceType) -> Self {
        self.device_type = Some(device_type);
        self
    }

    /// Independently enable supported extensions only if the base capability
    /// is available. Extensions must not require additional limit changes.
    #[must_use = "Include the resulting capability in a device request."]
    pub const fn with_extensions(mut self, extensions: wgpu::Features) -> Self {
        self.extensions = extensions;
        self
    }

    fn supported(
        &self,
        supported: wgpu::Features,
        limits: &wgpu::Limits,
        device_type: wgpu::DeviceType,
    ) -> bool {
        self.device_type.is_none_or(|kind| kind == device_type)
            && supported.contains(self.features)
            && self
                .minimum_limits
                .as_ref()
                .is_none_or(|minima| minima.check_limits(limits))
    }

    fn enable(&self, supported: wgpu::Features, descriptor: &mut wgpu::DeviceDescriptor<'_>) {
        descriptor.required_features |= self.features | (supported & self.extensions);
        if let Some(minima) = &self.minimum_limits {
            descriptor.required_limits = descriptor
                .required_limits
                .clone()
                .or_better_values_from(minima);
        }
    }
}

/// Device requirements, including mandatory and optional capabilities.
#[derive(Clone, Debug, Default)]
pub struct DeviceRequest<'a> {
    /// Explicit minimum capabilities and memory/tracing policy.
    pub descriptor: wgpu::DeviceDescriptor<'a>,
    /// Individual optional features, enabled independently when supported.
    pub optional_features: wgpu::Features,
    /// Capabilities that must be supported for the adapter to be eligible.
    pub required_capabilities: Vec<Capability>,
    /// Each capability contributes its features and limits together, or not at all.
    pub optional_capabilities: Vec<Capability>,
    /// Expand the requested limits without weakening explicit minima.
    pub limit_policy: LimitPolicy,
}

impl<'a> DeviceRequest<'a> {
    fn resolve(
        &self,
        supported: wgpu::Features,
        limits: &wgpu::Limits,
        device_type: wgpu::DeviceType,
    ) -> Result<wgpu::DeviceDescriptor<'a>> {
        let mut descriptor = self.descriptor.clone();
        let missing = descriptor.required_features - supported;
        ensure!(
            missing.is_empty(),
            "adapter lacks required GPU features: {missing:?}"
        );
        ensure!(
            descriptor.required_limits.check_limits(limits),
            "adapter does not satisfy requested GPU limits"
        );
        for capability in &self.required_capabilities {
            ensure!(
                capability.supported(supported, limits, device_type),
                "adapter lacks required GPU capability: {capability:?}"
            );
            capability.enable(supported, &mut descriptor);
        }
        descriptor.required_features |= supported & self.optional_features;
        for capability in &self.optional_capabilities {
            if capability.supported(supported, limits, device_type) {
                capability.enable(supported, &mut descriptor);
            }
        }
        match self.limit_policy {
            LimitPolicy::Required => {}
            LimitPolicy::BufferCapacity => {
                descriptor.required_limits.max_buffer_size = limits.max_buffer_size;
                descriptor.required_limits.max_storage_buffer_binding_size =
                    limits.max_storage_buffer_binding_size;
            }
            LimitPolicy::Adapter => descriptor.required_limits = limits.clone(),
        }
        Ok(descriptor)
    }

    fn resolve_adapter(&self, adapter: &wgpu::Adapter) -> Result<wgpu::DeviceDescriptor<'a>> {
        self.resolve(
            adapter.features(),
            &adapter.limits(),
            adapter.get_info().device_type,
        )
    }

    /// Request exactly the negotiated features and limits from the adapter.
    ///
    /// # Errors
    /// Returns unmet required capabilities or device creation failure.
    #[cfg_attr(
        target_arch = "wasm32",
        expect(
            clippy::future_not_send,
            reason = "WebGPU device creation awaits a browser-local WGPU future"
        )
    )]
    pub async fn open(&self, adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue)> {
        let descriptor = self.resolve_adapter(adapter)?;
        Ok(adapter.request_device(&descriptor).await?)
    }
}

/// Native adapter selection policy. Explicit requirements never silently fall
/// back to a different physical device class or name.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
pub enum AdapterSelection<'a> {
    /// Prefer the platform-selected adapter, otherwise rank eligible devices by power preference.
    Power(wgpu::PowerPreference),
    /// Require a matching adapter name substring, ignoring case.
    Name(&'a str),
    /// Require a particular physical device type.
    RequiredType(wgpu::DeviceType),
    /// Prefer a physical device type; otherwise use the first eligible adapter.
    PreferredType(wgpu::DeviceType),
}

/// Backend-scoped native instance. The host can create a window surface before
/// selecting its adapter; headless diagnostics use the same path without one.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub struct NativeInstance {
    instance: wgpu::Instance,
    backends: wgpu::Backends,
}

#[cfg(not(target_arch = "wasm32"))]
impl NativeInstance {
    /// Create an instance with the caller's native backend policy.
    #[must_use = "Use the instance to select an adapter or create a surface"]
    pub fn new(backends: wgpu::Backends) -> Self {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends;
        Self::from_descriptor(descriptor)
    }

    /// Create a native instance from a host's full descriptor, including a
    /// display connection when the selected backend requires one.
    #[must_use = "Use this instance for adapter selection and surface creation."]
    pub fn from_descriptor(descriptor: wgpu::InstanceDescriptor) -> Self {
        let backends = descriptor.backends;
        Self {
            instance: wgpu::Instance::new(descriptor),
            backends,
        }
    }

    /// Access the same instance for window surface creation.
    #[must_use = "Create surfaces on the instance used for adapter selection"]
    pub const fn instance(&self) -> &wgpu::Instance {
        &self.instance
    }

    /// Select a surface-compatible adapter using the same requirements as device creation.
    ///
    /// # Errors
    /// Returns an error when the requested adapter or capabilities are absent.
    pub async fn select(
        &self,
        selection: AdapterSelection<'_>,
        surface: Option<&wgpu::Surface<'_>>,
        request: &DeviceRequest<'_>,
    ) -> Result<wgpu::Adapter> {
        if let AdapterSelection::Power(power_preference) = selection
            && let Ok(adapter) = self
                .instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference,
                    compatible_surface: surface,
                    ..Default::default()
                })
                .await
            && request.resolve_adapter(&adapter).is_ok()
        {
            return Ok(adapter);
        }
        if let AdapterSelection::Name(name) = selection {
            ensure!(!name.is_empty(), "adapter name must not be empty");
        }
        let adapters = self.instance.enumerate_adapters(self.backends).await;
        adapters
            .into_iter()
            .filter(|adapter| {
                surface.is_none_or(|surface| adapter.is_surface_supported(surface))
                    && request.resolve_adapter(adapter).is_ok()
            })
            .filter_map(|adapter| {
                {
                    let info = adapter.get_info();
                    selection_rank(selection, &info.name, info.device_type)
                }
                .map(|rank| (rank, adapter))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, adapter)| adapter)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no eligible GPU adapter for {selection:?} satisfying the required features, limits and capability profiles"
                )
            })
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn selection_rank(
    selection: AdapterSelection<'_>,
    name: &str,
    device_type: wgpu::DeviceType,
) -> Option<u8> {
    match selection {
        AdapterSelection::Power(preference) => Some(match preference {
            wgpu::PowerPreference::None => 0,
            wgpu::PowerPreference::LowPower => match device_type {
                wgpu::DeviceType::IntegratedGpu => 0,
                wgpu::DeviceType::DiscreteGpu => 1,
                wgpu::DeviceType::Cpu => 3,
                _ => 2,
            },
            wgpu::PowerPreference::HighPerformance => match device_type {
                wgpu::DeviceType::DiscreteGpu => 0,
                wgpu::DeviceType::IntegratedGpu => 1,
                wgpu::DeviceType::Cpu => 3,
                _ => 2,
            },
        }),
        AdapterSelection::Name(pattern) => name
            .to_lowercase()
            .contains(&pattern.to_lowercase())
            .then_some(0),
        AdapterSelection::RequiredType(kind) => (device_type == kind).then_some(0),
        AdapterSelection::PreferredType(kind) => Some(u8::from(device_type != kind)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn explicit_adapter_selection_never_changes_requested_identity() {
        use wgpu::DeviceType::{DiscreteGpu, IntegratedGpu};
        assert_eq!(
            selection_rank(
                AdapterSelection::RequiredType(IntegratedGpu),
                "discrete",
                DiscreteGpu
            ),
            None
        );
        assert_eq!(
            selection_rank(
                AdapterSelection::PreferredType(IntegratedGpu),
                "discrete",
                DiscreteGpu
            ),
            Some(1)
        );
        assert_eq!(
            selection_rank(
                AdapterSelection::PreferredType(IntegratedGpu),
                "integrated",
                IntegratedGpu
            ),
            Some(0)
        );
        assert_eq!(
            selection_rank(
                AdapterSelection::Name("radeon"),
                "AMD Radeon",
                IntegratedGpu
            ),
            Some(0)
        );
        assert_eq!(
            selection_rank(AdapterSelection::Name("Radeon"), "GeForce", DiscreteGpu),
            None
        );
    }

    #[test]
    fn optional_features_are_indivisible_and_requirements_never_weaken() -> Result<()> {
        let timestamp = wgpu::Features::TIMESTAMP_QUERY;
        let inside = wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        let required = wgpu::Features::TEXTURE_COMPRESSION_BC;
        let independent = wgpu::Features::CLEAR_TEXTURE;
        let absent = wgpu::Features::TEXTURE_COMPRESSION_ASTC;
        let request = DeviceRequest {
            descriptor: wgpu::DeviceDescriptor {
                required_features: required,
                ..Default::default()
            },
            optional_features: independent | absent,
            optional_capabilities: vec![Capability::new(timestamp | inside)],
            ..Default::default()
        };
        let limits = wgpu::Limits::default();
        assert_eq!(
            request
                .resolve(
                    required | timestamp | independent,
                    &limits,
                    wgpu::DeviceType::IntegratedGpu
                )?
                .required_features,
            required | independent
        );
        assert_eq!(
            request
                .resolve(
                    required | timestamp | inside | independent,
                    &limits,
                    wgpu::DeviceType::IntegratedGpu
                )?
                .required_features,
            required | timestamp | inside | independent
        );
        assert!(
            request
                .resolve(timestamp | inside, &limits, wgpu::DeviceType::IntegratedGpu)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn optional_capability_requires_all_features_limits_and_adapter_class() -> Result<()> {
        use wgpu::{DeviceType, Features, Limits};
        let group = Features::BUFFER_BINDING_ARRAY | Features::STORAGE_RESOURCE_BINDING_ARRAY;
        let extension = Features::PARTIALLY_BOUND_BINDING_ARRAY;
        let required = Features::TEXTURE_COMPRESSION_BC;
        let request = DeviceRequest {
            descriptor: wgpu::DeviceDescriptor {
                required_features: required,
                required_limits: Limits {
                    max_texture_array_layers: 512,
                    ..Limits::default()
                },
                ..Default::default()
            },
            optional_capabilities: vec![
                Capability::new(group)
                    .with_minimum_limits(Limits {
                        max_binding_array_elements_per_shader_stage: 64,
                        min_storage_buffer_offset_alignment: 128,
                        ..Limits::default()
                    })
                    .with_extensions(extension)
                    .on_device_type(DeviceType::IntegratedGpu),
            ],
            ..Default::default()
        };
        let mut limits = Limits {
            max_texture_array_layers: 1024,
            max_binding_array_elements_per_shader_stage: 128,
            min_storage_buffer_offset_alignment: 64,
            ..Limits::default()
        };
        for (supported, kind) in [
            (
                required | Features::BUFFER_BINDING_ARRAY | extension,
                DeviceType::IntegratedGpu,
            ),
            (required | group | extension, DeviceType::DiscreteGpu),
        ] {
            let actual = request.resolve(supported, &limits, kind)?;
            assert_eq!(
                actual.required_features, required,
                "ineligible capability must not enable an extension or partial group"
            );
            assert_eq!(
                actual.required_limits, request.descriptor.required_limits,
                "ineligible capability cannot raise limits"
            );
        }
        limits.max_binding_array_elements_per_shader_stage = 63;
        let actual = request.resolve(
            required | group | extension,
            &limits,
            DeviceType::IntegratedGpu,
        )?;
        assert_eq!(
            actual.required_features, required,
            "all feature bits are insufficient without capacity"
        );
        assert_eq!(
            actual.required_limits, request.descriptor.required_limits,
            "missing capacity changes neither features nor limits"
        );
        limits.max_binding_array_elements_per_shader_stage = 128;
        let actual = request.resolve(
            required | group | extension,
            &limits,
            DeviceType::IntegratedGpu,
        )?;
        assert_eq!(
            actual.required_features,
            required | group | extension,
            "eligible capability includes its supported extension"
        );
        assert_eq!(
            actual
                .required_limits
                .max_binding_array_elements_per_shader_stage,
            64,
            "enable the minimum useful capacity"
        );
        assert_eq!(
            actual.required_limits.min_storage_buffer_offset_alignment, 128,
            "merge lower-is-better minima in the correct direction"
        );
        assert_eq!(
            actual.required_limits.max_texture_array_layers, 512,
            "preserve stronger workload requirements"
        );
        Ok(())
    }

    #[test]
    fn required_capability_rejects_an_ineligible_adapter() -> Result<()> {
        use wgpu::{DeviceType, Features, Limits};
        let group = Features::IMMEDIATES | Features::PRIMITIVE_INDEX;
        let request = DeviceRequest {
            required_capabilities: vec![Capability::new(group).with_minimum_limits(Limits {
                max_immediate_size: 8,
                ..Limits::default()
            })],
            ..Default::default()
        };
        let mut limits = Limits {
            max_immediate_size: 4,
            ..Limits::default()
        };
        assert!(
            request
                .resolve(group, &limits, DeviceType::DiscreteGpu)
                .is_err(),
            "a required feature group with insufficient limits is an error"
        );
        limits.max_immediate_size = 16;
        assert!(
            request
                .resolve(Features::IMMEDIATES, &limits, DeviceType::DiscreteGpu)
                .is_err(),
            "a required feature group cannot be partially enabled"
        );
        let descriptor = request.resolve(group, &limits, DeviceType::DiscreteGpu)?;
        assert_eq!(
            descriptor.required_features, group,
            "required profile enables the whole group"
        );
        assert_eq!(
            descriptor.required_limits.max_immediate_size, 8,
            "required profile supplies its minimum limit"
        );
        Ok(())
    }

    #[test]
    fn full_buffer_capacity_preserves_other_limits_and_minima() -> Result<()> {
        let limits = wgpu::Limits {
            max_buffer_size: 1 << 30,
            max_storage_buffer_binding_size: 1 << 29,
            ..Default::default()
        };
        let mut request = DeviceRequest {
            limit_policy: LimitPolicy::BufferCapacity,
            ..Default::default()
        };
        let resolved = request
            .resolve(
                wgpu::Features::empty(),
                &limits,
                wgpu::DeviceType::IntegratedGpu,
            )?
            .required_limits;
        assert_eq!(resolved.max_buffer_size, limits.max_buffer_size);
        assert_eq!(
            resolved.max_storage_buffer_binding_size,
            limits.max_storage_buffer_binding_size
        );
        assert_eq!(
            resolved.max_texture_array_layers,
            wgpu::Limits::default().max_texture_array_layers
        );
        request.limit_policy = LimitPolicy::Adapter;
        assert_eq!(
            request
                .resolve(
                    wgpu::Features::empty(),
                    &limits,
                    wgpu::DeviceType::IntegratedGpu
                )?
                .required_limits,
            limits,
            "full-adapter policy requests every limit"
        );
        request.limit_policy = LimitPolicy::Required;
        assert_eq!(
            request
                .resolve(
                    wgpu::Features::empty(),
                    &limits,
                    wgpu::DeviceType::IntegratedGpu
                )?
                .required_limits,
            wgpu::Limits::default(),
            "required-only policy does not expand unrelated limits"
        );
        request.descriptor.required_limits.max_buffer_size = limits.max_buffer_size + 1;
        for limit_policy in [
            LimitPolicy::Required,
            LimitPolicy::BufferCapacity,
            LimitPolicy::Adapter,
        ] {
            request.limit_policy = limit_policy;
            assert!(
                request
                    .resolve(
                        wgpu::Features::empty(),
                        &limits,
                        wgpu::DeviceType::IntegratedGpu
                    )
                    .is_err(),
                "no expansion policy may conceal unmet minima"
            );
        }
        Ok(())
    }
}
