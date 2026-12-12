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

/// Requirements for a device, including indivisible optional feature groups.
#[derive(Clone, Debug, Default)]
pub struct DeviceRequest<'a> {
    /// Explicit minimum capabilities and memory/tracing policy.
    pub descriptor: wgpu::DeviceDescriptor<'a>,
    /// Individual optional features, enabled independently when supported.
    pub optional_features: wgpu::Features,
    /// Each group is enabled in its entirety, or not at all.
    pub optional_feature_groups: &'a [wgpu::Features],
    /// Expand the requested limits without weakening explicit minima.
    pub limit_policy: LimitPolicy,
}

impl<'a> DeviceRequest<'a> {
    fn resolve(
        &self,
        supported: wgpu::Features,
        limits: &wgpu::Limits,
    ) -> Result<wgpu::DeviceDescriptor<'a>> {
        let mut descriptor = self.descriptor.clone();
        let missing = descriptor.required_features - supported;
        ensure!(
            missing.is_empty(),
            "adapter lacks required GPU features: {missing:?}"
        );
        descriptor.required_features |= supported & self.optional_features;
        for &group in self.optional_feature_groups {
            if supported.contains(group) {
                descriptor.required_features |= group;
            }
        }
        ensure!(
            descriptor.required_limits.check_limits(limits),
            "adapter does not satisfy requested GPU limits"
        );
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
        let descriptor = self.resolve(adapter.features(), &adapter.limits())?;
        Ok(adapter.request_device(&descriptor).await?)
    }
}

/// Native adapter selection policy. Explicit requirements never silently fall
/// back to a different physical device class or name.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
pub enum AdapterSelection<'a> {
    /// Delegate ordinary power preference to WebGPU's adapter request.
    Power(wgpu::PowerPreference),
    /// Require a matching adapter name substring.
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

    /// Select a surface-compatible adapter, checking required feature support.
    ///
    /// # Errors
    /// Returns an error when the requested adapter or capabilities are absent.
    pub async fn select(
        &self,
        selection: AdapterSelection<'_>,
        surface: Option<&wgpu::Surface<'_>>,
        required: wgpu::Features,
    ) -> Result<wgpu::Adapter> {
        if let AdapterSelection::Power(power_preference) = selection {
            let adapter = self
                .instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference,
                    compatible_surface: surface,
                    ..Default::default()
                })
                .await?;
            ensure!(
                adapter.features().contains(required),
                "selected adapter lacks required GPU features: {:?}",
                required - adapter.features()
            );
            return Ok(adapter);
        }
        if let AdapterSelection::Name(name) = selection {
            ensure!(!name.is_empty(), "adapter name must not be empty");
        }
        let adapters = self.instance.enumerate_adapters(self.backends).await;
        adapters
            .into_iter()
            .filter(|adapter| {
                adapter.features().contains(required)
                    && surface.is_none_or(|surface| adapter.is_surface_supported(surface))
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
                    "no eligible GPU adapter for {selection:?} (required features: {required:?})"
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
        AdapterSelection::Power(_) => Some(0),
        AdapterSelection::Name(pattern) => name.contains(pattern).then_some(0),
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
                AdapterSelection::Name("Radeon"),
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
            optional_feature_groups: &[timestamp | inside],
            ..Default::default()
        };
        let limits = wgpu::Limits::default();
        assert_eq!(
            request
                .resolve(required | timestamp | independent, &limits)?
                .required_features,
            required | independent
        );
        assert_eq!(
            request
                .resolve(required | timestamp | inside | independent, &limits)?
                .required_features,
            required | timestamp | inside | independent
        );
        assert!(request.resolve(timestamp | inside, &limits).is_err());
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
            .resolve(wgpu::Features::empty(), &limits)?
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
                .resolve(wgpu::Features::empty(), &limits)?
                .required_limits,
            limits,
            "full-adapter policy requests every limit"
        );
        request.limit_policy = LimitPolicy::Required;
        assert_eq!(
            request
                .resolve(wgpu::Features::empty(), &limits)?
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
                request.resolve(wgpu::Features::empty(), &limits).is_err(),
                "no expansion policy may conceal unmet minima"
            );
        }
        Ok(())
    }
}
