// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! Floating-origin and integer/fractional material coordinates.

use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};

/// Shared shader representation and camera-relative subtraction.
pub const SPLIT_POSITION_WGSL: &str = include_str!("position.wgsl");

/// A world-space Cartesian position encoded as a rounded f32 value and
/// a separately rounded residual. Each vector occupies one GPU vec4.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct SplitPosition {
    /// Rounded high Cartesian words, with a zero padding word.
    pub high: [f32; 4],
    /// Residual Cartesian words, with a zero padding word.
    pub low: [f32; 4],
}

impl SplitPosition {
    /// Split before narrowing, so local render displacements need not
    /// lose sub-metre detail even at planetary distances.
    ///
    /// # Errors
    /// Rejects nonfinite or f32-unrepresentable coordinates.
    pub fn new(position: [f64; 3]) -> Result<Self> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "The high and residual words intentionally round separately to the GPU f32 ABI."
        )]
        let high = position.map(|value| value as f32);
        ensure!(
            high.into_iter().all(f32::is_finite),
            "world origin is not representable"
        );
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Round the bounded f64 residual to a GPU word."
        )]
        let low: [f32; 3] = std::array::from_fn(|i| (position[i] - f64::from(high[i])) as f32);
        Ok(Self {
            high: [high[0], high[1], high[2], 0.0],
            low: [low[0], low[1], low[2], 0.0],
        })
    }

    /// Reconstruct the represented origin in host precision.
    #[must_use = "Use both position words for host geometry"]
    pub fn reconstruct(self) -> [f64; 3] {
        std::array::from_fn(|i| f64::from(self.high[i]) + f64::from(self.low[i]))
    }

    /// Evaluate the same relative-position expression as the GPU.
    #[must_use = "Subtract high and low words separately before adding"]
    pub fn relative_to(self, reference: Self) -> [f32; 3] {
        std::array::from_fn(|i| {
            (self.high[i] - reference.high[i]) + (self.low[i] - reference.low[i])
        })
    }
}

/// Material-coordinate cell and fractional repeat phase, independent of
/// a world-space projection. Fractions use the half-open interval [0, 1).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct TexturePhase {
    /// Signed lattice cell in each projected coordinate.
    pub cells: [i32; 2],
    /// Fractional position within each cell.
    pub fraction: [f32; 2],
}

impl TexturePhase {
    /// Compute one repeat lattice from precise projected coordinates.
    /// A zero repeat frequency disables the phase.
    ///
    /// # Errors
    /// Rejects nonfinite inputs, negative frequencies or lattice indices
    /// that leave no room for the neighboring cell in a signed GPU word.
    pub fn new(coordinates: [f64; 2], repeats_per_metre: f32) -> Result<Self> {
        ensure!(
            coordinates.into_iter().all(f64::is_finite)
                && repeats_per_metre.is_finite()
                && repeats_per_metre >= 0.0,
            "invalid texture phase coordinates or frequency"
        );
        if repeats_per_metre == 0.0 {
            return Ok(Self::default());
        }
        let mut phase = Self::default();
        for (i, value) in coordinates.into_iter().enumerate() {
            (phase.cells[i], phase.fraction[i]) =
                cell_fraction(value * f64::from(repeats_per_metre))?;
        }
        Ok(phase)
    }
}

/// Integer cell and correctly rounded half-open fractional shader phase.
#[expect(
    clippy::cast_possible_truncation,
    reason = "The integer cell is range checked, and the fractional GPU word is rounded with a carry."
)]
fn cell_fraction(cycles: f64) -> Result<(i32, f32)> {
    let mut cell = cycles.floor();
    let mut fraction = (cycles - cell) as f32;
    if fraction >= 1.0 {
        cell += 1.0;
        fraction = 0.0;
    }
    ensure!(
        cell >= f64::from(i32::MIN) && cell < f64::from(i32::MAX),
        "texture cell index outside signed 32-bit range"
    );
    Ok((cell as i32, fraction))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_origin_shader_records_match_host_layout() -> Result<()> {
        use crate::terrain::{arena::PatchAnchor, support::VisualPose};
        use std::mem::offset_of;
        let source = concat!(
            include_str!("position.wgsl"),
            include_str!("../terrain/patch_anchor.wgsl.inc"),
            include_str!("../terrain/visual_pose.wgsl.inc"),
        );
        let module = naga::front::wgsl::parse_str(source)
            .map_err(|error| anyhow::anyhow!(error.emit_to_string(source)))?;
        for (name, size, offsets) in [
            (
                "SplitPosition",
                size_of::<SplitPosition>(),
                [
                    offset_of!(SplitPosition, high),
                    offset_of!(SplitPosition, low),
                ],
            ),
            (
                "TexturePhase",
                size_of::<TexturePhase>(),
                [
                    offset_of!(TexturePhase, cells),
                    offset_of!(TexturePhase, fraction),
                ],
            ),
            (
                "PatchAnchor",
                size_of::<PatchAnchor>(),
                [
                    offset_of!(PatchAnchor, position),
                    offset_of!(PatchAnchor, phase),
                ],
            ),
            (
                "VisualPose",
                size_of::<VisualPose>(),
                [
                    offset_of!(VisualPose, origin),
                    offset_of!(VisualPose, correction),
                ],
            ),
        ] {
            let ty = module
                .types
                .iter()
                .find_map(|(_, ty)| (ty.name.as_deref() == Some(name)).then_some(ty))
                .ok_or_else(|| anyhow::anyhow!("missing shader record {name}"))?;
            let naga::TypeInner::Struct { members, span } = &ty.inner else {
                anyhow::bail!("shader record {name} is not a struct");
            };
            assert_eq!(*span, u32::try_from(size)?, "record extent {name}");
            assert_eq!(members.len(), offsets.len(), "member count {name}");
            for (member, offset) in members.iter().zip(offsets) {
                assert_eq!(
                    member.offset,
                    u32::try_from(offset)?,
                    "member offset {name}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn split_positions_preserve_local_relief_at_large_origins() -> Result<()> {
        for origin in [
            [200.0, 140.0, 400.0],
            [-1_200_000.0, 0.0, 1_200_000.0],
            [-18_000_000.0, 9_000_000.0, 1_000_000.0],
        ] {
            let camera = SplitPosition::new(origin)?;
            for offset in [
                [0.003_125, -0.002, 0.006_25],
                [2.75, -4.25, 0.4],
                [400.0, 100.0, -200.0],
            ] {
                let position = SplitPosition::new(std::array::from_fn(|i| origin[i] + offset[i]))?;
                let relative = position.relative_to(camera);
                for i in 0..3 {
                    assert!(
                        (f64::from(relative[i]) - offset[i]).abs() < 4e-5,
                        "split position preserves local displacement on axis {i}"
                    );
                }
            }
        }
        assert!(
            SplitPosition::new([f64::MAX; 3]).is_err(),
            "GPU representation must not overflow"
        );
        assert!(
            SplitPosition::new([f64::NAN; 3]).is_err(),
            "nonfinite origin rejected"
        );
        Ok(())
    }

    #[test]
    fn phase_carries_and_rejects_lattice_overflow() -> Result<()> {
        for (value, cell, fraction) in [
            (-0.25, -1, 0.75),
            (1.0 - 1e-12, 1, 0.0),
            (f64::from(i32::MIN), i32::MIN, 0.0),
        ] {
            let actual = TexturePhase::new([value; 2], 1.0)?;
            assert_eq!(actual.cells, [cell; 2], "signed floor and carry");
            assert_eq!(
                actual.fraction.map(f32::to_bits),
                [f32::to_bits(fraction); 2],
                "rounded half-open fraction"
            );
        }
        assert!(
            TexturePhase::new([f64::from(i32::MAX); 2], 1.0).is_err(),
            "reserve neighboring signed cell"
        );
        assert!(
            TexturePhase::new([f64::NAN; 2], 1.0).is_err(),
            "reject nonfinite coordinates"
        );
        assert!(
            TexturePhase::new([0.0; 2], -1.0).is_err(),
            "reject negative frequency"
        );
        assert_eq!(
            TexturePhase::new([0.0; 2], 0.0)?,
            TexturePhase::default(),
            "zero frequency disables phase"
        );
        Ok(())
    }

    #[test]
    fn split_texture_phase_preserves_centimetre_offsets_on_negative_and_positive_axes() -> Result<()>
    {
        let frequency = 0.003_f32;
        for base in [-20_000_000.0, -1_200_000.0, 1_200_000.0, 20_000_000.0] {
            let projected = |x| -> Result<_> {
                let [x, _, z] = SplitPosition::new([x, 17.0, -base])?.reconstruct();
                TexturePhase::new([x, z], frequency)
            };
            let phase = projected(base)?;
            let other = projected(base + 0.01)?;
            for (i, value) in [base, -base].into_iter().enumerate() {
                let actual = f64::from(phase.cells[i]) + f64::from(phase.fraction[i]);
                assert!(
                    value.mul_add(-f64::from(frequency), actual).abs() < 2e-7,
                    "large lattice remains precise"
                );
            }
            let difference = f64::from(other.cells[0] - phase.cells[0])
                + f64::from(other.fraction[0] - phase.fraction[0]);
            assert!(
                0.01_f64.mul_add(-f64::from(frequency), difference).abs() < 3e-7,
                "centimetre motion remains visible"
            );
        }
        Ok(())
    }
}
