// Copyright 2026 codeandsolder and the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! GPU vegetation presentation, independent of canonical world generation.
//!
//! Ported from Proland commit 657c116ec960d7f8a614e6860c0f723dc6a78d91.
//! The CPU generator remains in Proland. This runtime owns the GPU buffers,
//! culling, render tiers, source materials, wind and impostor presentation.

/// Deterministic reference atlas baking.
pub mod atlas_bake;
/// Source billboard geometry.
pub mod billboard;
/// Shared foliage card materials and textures.
pub mod canopy_card;
/// Resident GPU candidate compaction and visibility.
pub mod gpu;
/// Source meshes, impostors, render pipelines and indirect drawing.
pub mod impostor;
/// Source texture inputs and sampling.
pub mod material;
mod module_bake;
/// Procedural geometry to GPU render representation.
pub mod procedural;
/// Source-space wind deformation.
pub mod wind;

/// Invalid vegetation runtime input or resource extent.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    /// Invalid renderer configuration or source data.
    #[error("invalid vegetation configuration: {0}")]
    InvalidConfiguration(&'static str),
    /// An index or resource extent cannot be represented.
    #[error("vegetation index or extent overflow")]
    IndexOverflow,
    /// A GPU upload could not allocate or map its destination.
    #[error("GPU upload: {0}")]
    Upload(String),
    /// Invalid dense record transfer plan.
    #[error(transparent)]
    DenseUpload(#[from] crate::buffer::DenseUploadError),
}

/// Result of a vegetation runtime operation.
pub type Result<T> = core::result::Result<T, Error>;

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Upload(error.to_string())
    }
}
