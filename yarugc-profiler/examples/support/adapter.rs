// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Explicit physical-adapter selection for reproducible native measurements.

use anyhow::Result;
use yarugc_engine::device::{AdapterSelection, DeviceRequest, NativeInstance};

pub(crate) fn select(
    instance: &NativeInstance,
    name: Option<&str>,
    surface: Option<&wgpu::Surface<'_>>,
    request: &DeviceRequest<'_>,
) -> Result<wgpu::Adapter> {
    let selection = name.map_or_else(
        || AdapterSelection::Power(wgpu::PowerPreference::default()),
        AdapterSelection::Name,
    );
    pollster::block_on(instance.select(selection, surface, request))
}
