// Copyright 2026 the YARUGC Authors
// SPDX-License-Identifier: Apache-2.0

//! CPU broad-phase comparison using adaptive cube-sphere viewpoint cuts.

use std::{
    error::Error,
    hint::black_box,
    io,
    time::{Duration, Instant},
};
use yarugc_engine::planetmap::{Chunk, cache::viewpoint_refinement, cubemap::Face};
use yarugc_engine::terrain::support::SupportCandidates;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const RADIUS_M: f64 = 600_000.0;
const ANGULAR_MARGIN: f64 = 1e-8;
const ROUNDS: usize = 4;

fn cut(clearance_m: f64, depth: u8) -> Result<Vec<Chunk>> {
    let center = Chunk::try_new(4, Face::Px, 7, 9)?.origin::<f64>();
    let viewpoint = [(center.into_inner() * (1.0 + clearance_m / RADIUS_M)).into()];
    let refine = viewpoint_refinement(&viewpoint);
    let mut pending = Face::iter().map(Chunk::root).collect::<Vec<_>>();
    let mut leaves = Vec::new();
    while let Some(chunk) = pending.pop() {
        if chunk.depth() < depth && refine(&chunk) {
            pending.extend(
                chunk
                    .children()
                    .ok_or_else(|| io::Error::other("invalid benchmark cut depth"))?,
            );
        } else {
            leaves.push(chunk);
        }
    }
    Ok(leaves)
}

struct Cap {
    center: [f64; 3],
    cosine: f64,
}

impl Cap {
    fn new(chunk: Chunk) -> Self {
        let center = chunk.origin::<f64>();
        Self {
            center: [center.x, center.y, center.z],
            cosine: (chunk.angular_radius_bound() + ANGULAR_MARGIN).cos(),
        }
    }

    fn includes(&self, direction: [f64; 3]) -> bool {
        self.center
            .into_iter()
            .zip(direction)
            .map(|(a, b)| a * b)
            .sum::<f64>()
            >= self.cosine
    }
}

fn measure(
    directions: &[[f64; 3]],
    mut query: impl FnMut([f64; 3], &mut Vec<usize>) -> Result<()>,
) -> Result<(Duration, usize)> {
    let mut output = Vec::new();
    let mut candidates = 0;
    let start = Instant::now();
    for _ in 0..ROUNDS {
        for &direction in directions {
            output.clear();
            query(black_box(direction), &mut output)?;
            candidates += black_box(output.len());
        }
    }
    Ok((start.elapsed(), candidates))
}

fn exhaustive(caps: impl Iterator<Item = Cap>, direction: [f64; 3], output: &mut Vec<usize>) {
    output.extend(
        caps.enumerate()
            .filter(|(_, cap)| cap.includes(direction))
            .map(|(i, _)| i),
    );
}

fn verify(index: &SupportCandidates, caps: &[Cap], directions: &[[f64; 3]]) -> Result<usize> {
    let mut actual = Vec::new();
    let mut extra = 0;
    for &direction in directions {
        index.query(direction, &mut actual)?;
        let mut expected = 0;
        for (i, cap) in caps.iter().enumerate() {
            if cap.includes(direction) {
                expected += 1;
                if actual.binary_search(&i).is_err() {
                    return Err(
                        io::Error::other("indexed broad phase lost a reference candidate").into(),
                    );
                }
            }
        }
        extra += actual.len() - expected;
    }
    Ok(extra)
}

fn benchmark(clearance_m: f64, depth: u8) -> Result<()> {
    let chunks = cut(clearance_m, depth)?;
    let start = Instant::now();
    let caps = chunks.iter().copied().map(Cap::new).collect::<Vec<_>>();
    let linear_build = start.elapsed();
    let start = Instant::now();
    let index = SupportCandidates::new(chunks.iter().copied(), ANGULAR_MARGIN)?;
    let cached_build = start.elapsed();
    let directions = caps.iter().map(|cap| cap.center).collect::<Vec<_>>();
    let extra = verify(&index, &caps, &directions)?;
    let (original, original_count) = measure(&directions, |direction, output| {
        exhaustive(chunks.iter().copied().map(Cap::new), direction, output);
        Ok(())
    })?;
    let (linear, linear_count) = measure(&directions, |direction, output| {
        output.extend(
            caps.iter()
                .enumerate()
                .filter(|(_, cap)| cap.includes(direction))
                .map(|(i, _)| i),
        );
        Ok(())
    })?;
    let (cached, cached_count) = measure(&directions, |direction, output| {
        index.query(direction, output)?;
        Ok(())
    })?;
    if original_count != linear_count || cached_count != linear_count + extra * ROUNDS {
        return Err(io::Error::other("benchmark candidate counts differ from reference").into());
    }
    println!(
        "SUPPORT_CANDIDATES clearance_m={clearance_m} depth={depth} patches={} queries={} original_ms={:.3} linear_build_ms={:.3} linear_ms={:.3} cached_build_ms={:.3} cached_ms={:.3} candidates={cached_count} conservative_extra={extra}",
        chunks.len(),
        directions.len() * ROUNDS,
        original.as_secs_f64() * 1000.0,
        linear_build.as_secs_f64() * 1000.0,
        linear.as_secs_f64() * 1000.0,
        cached_build.as_secs_f64() * 1000.0,
        cached.as_secs_f64() * 1000.0,
    );
    Ok(())
}

#[test]
#[ignore = "CPU broad-phase benchmark"]
fn adaptive_support_candidate_benchmark() -> Result<()> {
    for clearance in [2.0, 100.0, 1000.0] {
        benchmark(clearance, 15)?;
    }
    Ok(())
}
