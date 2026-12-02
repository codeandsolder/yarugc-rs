// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Shared adapter and device negotiation; applications supply workload policy.

use anyhow::{Result, ensure};

/// The complete feature group needed for encoder-level GPU timestamps.
pub const ENCODER_TIMESTAMPS: wgpu::Features =
    wgpu::Features::TIMESTAMP_QUERY.union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);

/// Requirements for a device, including indivisible optional feature groups.
#[derive(Clone, Debug, Default)]
pub struct DeviceRequest<'a> {
    /// Explicit minimum capabilities and memory/tracing policy.
    pub descriptor: wgpu::DeviceDescriptor<'a>,
    /// Each group is enabled in its entirety, or not at all.
    pub optional_feature_groups: &'a [wgpu::Features],
    /// Request the adapter's full buffer and storage-binding capacity, without
    /// reducing any explicitly required minimum.
    pub maximum_buffer_capacity: bool,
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
        for &group in self.optional_feature_groups {
            if supported.contains(group) {
                descriptor.required_features |= group;
            }
        }
        if self.maximum_buffer_capacity {
            descriptor.required_limits.max_buffer_size = descriptor
                .required_limits
                .max_buffer_size
                .max(limits.max_buffer_size);
            descriptor.required_limits.max_storage_buffer_binding_size = descriptor
                .required_limits
                .max_storage_buffer_binding_size
                .max(limits.max_storage_buffer_binding_size);
        }
        ensure!(
            descriptor.required_limits.check_limits(limits),
            "adapter does not satisfy requested GPU limits"
        );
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
        let request = DeviceRequest {
            descriptor: wgpu::DeviceDescriptor {
                required_features: required,
                ..Default::default()
            },
            optional_feature_groups: &[timestamp | inside],
            ..Default::default()
        };
        let limits = wgpu::Limits::default();
        assert_eq!(
            request
                .resolve(required | timestamp, &limits)?
                .required_features,
            required
        );
        assert_eq!(
            request
                .resolve(required | timestamp | inside, &limits)?
                .required_features,
            required | timestamp | inside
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
            maximum_buffer_capacity: true,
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
        request.descriptor.required_limits.max_buffer_size = limits.max_buffer_size + 1;
        assert!(request.resolve(wgpu::Features::empty(), &limits).is_err());
        Ok(())
    }
}
