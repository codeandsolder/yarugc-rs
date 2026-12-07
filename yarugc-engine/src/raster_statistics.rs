// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Hardware pipeline counters for triangle-list draw scopes.
//!
//! Clipping output may contain newly generated triangles, and fragment shader
//! invocations include overdraw and helper lanes. Neither is visible area.

use crate::{gpu_work::Recording, readback::RecordedReadback};
use std::io;

/// Feature required by hardware raster statistics.
pub const FEATURES: wgpu::Features = wgpu::Features::PIPELINE_STATISTICS_QUERY;

const COUNTERS: wgpu::PipelineStatisticsTypes = wgpu::PipelineStatisticsTypes::CLIPPER_INVOCATIONS
    .union(wgpu::PipelineStatisticsTypes::CLIPPER_PRIMITIVES_OUT)
    .union(wgpu::PipelineStatisticsTypes::FRAGMENT_SHADER_INVOCATIONS);

/// Hardware counter order matches the query flag declaration order.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RasterCounters {
    /// Primitives entering the clipper.
    pub clipper_invocations: u64,
    /// Primitives leaving the clipper, including subdivision at clip planes.
    pub clipper_primitives_out: u64,
    /// Fragment shader invocations, including overdraw and helper invocations.
    pub fragment_invocations: u64,
}

/// Reusable query storage. Each draw scope uses one query; the caller must
/// record every requested query exactly once before resolving the result.
#[derive(Debug)]
pub struct RasterStatistics {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    count: u32,
}

impl RasterStatistics {
    /// Allocate three hardware counters per named caller-owned draw scope.
    ///
    /// # Errors
    /// Rejects invalid counts and unsupported devices.
    pub fn new(device: &wgpu::Device, count: u32) -> io::Result<Self> {
        if count == 0
            || count > wgpu::QUERY_SET_MAX_QUERIES
            || !device.features().contains(FEATURES)
        {
            return Err(io::Error::other(
                "invalid or unsupported raster statistics query set",
            ));
        }
        let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("raster scope counters"),
            count,
            ty: wgpu::QueryType::PipelineStatistics(COUNTERS),
        });
        let resolved = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("resolved raster scope counters"),
            size: u64::from(count) * size_of::<RasterCounters>() as u64,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Ok(Self {
            queries,
            resolved,
            count,
        })
    }

    /// Enclose actual draw commands in a single non-nested statistics query.
    ///
    /// # Errors
    /// Rejects a query index outside the allocated scope count.
    pub fn measure<'pass, T>(
        &self,
        pass: &mut wgpu::RenderPass<'pass>,
        index: u32,
        draw: impl FnOnce(&mut wgpu::RenderPass<'pass>) -> T,
    ) -> io::Result<T> {
        if index >= self.count {
            return Err(io::Error::other("raster statistics index out of bounds"));
        }
        pass.begin_pipeline_statistics_query(&self.queries, index);
        let result = draw(pass);
        pass.end_pipeline_statistics_query();
        Ok(result)
    }

    /// Resolve all scopes into a private, submission-tracked snapshot.
    ///
    /// The caller records all scopes in the same recording before invoking
    /// this method. Each result owns its staging storage, so a later frame
    /// cannot overwrite a pending readback.
    #[must_use = "Begin mapping the statistics snapshot after submission"]
    pub fn resolve(
        &self,
        device: &wgpu::Device,
        recording: &mut Recording,
    ) -> RecordedReadback<RasterCounters> {
        recording
            .encoder()
            .resolve_query_set(&self.queries, 0..self.count, &self.resolved, 0);
        RecordedReadback::copy(device, recording, &self.resolved, 0, self.resolved.size())
    }
}
