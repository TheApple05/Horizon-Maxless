use super::noise::{altitude_seed, at, blend, noise, smooth, split, unit};
use num_bigint::BigInt;

/// Extra samples serve the floor immediately below the resident window. The
/// same cave floor must produce the same decoration after a window shift.
const BELOW: i32 = 16;
const ABOVE: i32 = 17;
pub const FIRST: i32 = super::MIN - BELOW;
pub const LAST: i32 = super::MAX + ABOVE;
pub(super) const HEIGHT: usize = (LAST - FIRST + 1) as usize;
// Two interpolation endpoints and the possible initial offset on the densest grid.
const MAX_ROWS: usize = (HEIGHT - 1).div_ceil(32) + 2;

struct Axis {
    seeds: Vec<u64>,
    row_at: [u8; HEIGHT],
    horizontal: i64,
    // Contiguous runs of vertical samples with the same pair of lattice rows.
    spans: Vec<(usize, usize)>,
    weights: [f32; HEIGHT],
}

impl Axis {
    fn new(seed: u64, origin: &BigInt, vertical: i32, horizontal: i64) -> Self {
        let (start, rem) = split(&(origin + FIRST), vertical);
        let rows = (rem + LAST - FIRST) / vertical + 2;
        debug_assert!(rows as usize <= MAX_ROWS);
        let seeds = (0..rows)
            .map(|i| altitude_seed(seed, &(&start + i)))
            .collect();
        let row_at = std::array::from_fn(|i| ((rem + i as i32) / vertical) as u8);
        let weights =
            std::array::from_fn(|i| smooth(((rem + i as i32) % vertical) as f32 / vertical as f32));
        let mut spans = Vec::new();
        let mut first = 0;
        while first < HEIGHT {
            let end = (first + (vertical - (rem + first as i32).rem_euclid(vertical)) as usize)
                .min(HEIGHT);
            spans.push((first, end));
            first = end;
        }
        Self {
            spans,
            weights,
            seeds,
            row_at,
            horizontal,
        }
    }

    fn sample_line(&self, x: i64, z: i64) -> [f32; MAX_ROWS] {
        let mut line = [0.0; MAX_ROWS];
        for (&seed, slot) in self.seeds.iter().zip(&mut line) {
            *slot = noise(seed, x, z, self.horizontal);
        }
        line
    }

    /// All sixteen x lanes share z and span at most two horizontal cells.
    /// Hash each grid corner once per altitude row, keeping the same x-then-z
    /// interpolation as a single noise sample.
    fn fill_row(
        &self,
        x: i64,
        z: i64,
        lines: &mut [CaveLine; 16],
        field: impl Fn(&mut CaveLine) -> &mut [f32; MAX_ROWS],
        low: usize,
        high: usize,
    ) {
        let period = self.horizontal;
        let gx = x.div_euclid(period);
        let gz = z.div_euclid(period);
        let tz = smooth(z.rem_euclid(period) as f32 / period as f32);
        let start = x.rem_euclid(period);
        let positions: [(usize, f32); 16] = std::array::from_fn(|i| {
            let offset = start + i as i64;
            let cell = i64::from(offset >= period);
            (
                cell as usize,
                smooth((offset - cell * period) as f32 / period as f32),
            )
        });
        let first = usize::from(self.row_at[low]);
        let last = usize::from(self.row_at[high]) + 1;
        for (iy, &seed) in (first..=last).zip(&self.seeds[first..=last]) {
            let corners: [[f32; 3]; 2] = std::array::from_fn(|dz| {
                std::array::from_fn(|dx| unit(at(seed, gx + dx as i64, gz + dz as i64)))
            });
            for ((cell, tx), lane) in positions.iter().copied().zip(&mut *lines) {
                let a = blend(corners[0][cell], corners[0][cell + 1], tx);
                let b = blend(corners[1][cell], corners[1][cell + 1], tx);
                field(lane)[iy] = blend(a, b, tz) * 2.0 - 1.0;
            }
        }
    }

    /// Each run has two fixed endpoints and contiguous interpolation weights.
    /// The inner loop can evaluate several adjacent heights together.
    fn expand(&self, line: &[f32; MAX_ROWS], start: usize, end: usize) -> [f32; HEIGHT] {
        let mut out = [0.; HEIGHT];
        for (row, &(lo, hi)) in self.spans.iter().enumerate() {
            if lo >= end {
                break;
            }
            if hi <= start {
                continue;
            }
            let lo = lo.max(start);
            let hi = hi.min(end);
            let a = line[row];
            let b = line[row + 1];
            for (v, &w) in out[lo..hi].iter_mut().zip(&self.weights[lo..hi]) {
                *v = blend(a, b, w);
            }
        }
        out
    }

    #[inline]
    fn sample(&self, line: &[f32; MAX_ROWS], index: usize) -> f32 {
        let i = usize::from(self.row_at[index]);
        blend(line[i], line[i + 1], self.weights[index])
    }
}

pub struct Caves {
    tunnel: Axis,
    cross: Axis,
    chamber: Axis,
}
#[derive(Clone, Copy, Default)]
pub struct CaveLine {
    tunnel: [f32; MAX_ROWS],
    cross: [f32; MAX_ROWS],
    chamber: [f32; MAX_ROWS],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoneSample(u8);

impl StoneSample {
    #[inline]
    pub fn open(self) -> bool {
        self.0 & 1 != 0
    }
    #[inline]
    pub fn lush(self) -> bool {
        self.0 & 2 != 0
    }
    #[inline]
    pub fn karst(self) -> bool {
        self.0 & 4 != 0
    }
    #[inline]
    pub fn tuff(self) -> bool {
        self.0 & 8 != 0
    }
    #[inline]
    pub fn andesite(self) -> bool {
        self.0 & 16 != 0
    }
    #[inline]
    pub fn dripstone_biome(self) -> bool {
        self.0 & 32 != 0
    }

    #[inline]
    fn classify(tunnel: f32, cross: f32, chamber: f32, lid: f32, can_open: bool) -> Self {
        let passage = (tunnel + 0.18 * chamber).abs() + lid < 0.15 + 0.04 * chamber
            && (cross - 0.12 * tunnel).abs() + lid < 0.34;
        let fissure =
            cross < -0.30 && chamber > -0.05 && (tunnel - 0.40 * chamber).abs() + lid < 0.13;
        let open = can_open && (passage || fissure || chamber > 0.48 + cross * 0.10 + lid);
        let lush = chamber > 0.22 && cross > -0.06 && tunnel < 0.50;
        let karst = chamber > 0.10 && cross < -0.22;
        let band = tunnel + 0.45 * cross;
        Self(
            u8::from(open)
                | (u8::from(lush) << 1)
                | (u8::from(karst) << 2)
                | (u8::from(band > 0.68) << 3)
                | (u8::from(band < -0.68) << 4)
                | (u8::from(band < -0.4) << 5),
        )
    }
}

impl Caves {
    pub fn new(seed: u64, origin: &BigInt) -> Self {
        Self {
            tunnel: Axis::new(seed ^ 1201, origin, 32, 76),
            cross: Axis::new(seed ^ 1319, origin, 65, 38),
            chamber: Axis::new(seed ^ 1459, origin, 48, 57),
        }
    }

    pub fn open_at_surface(&self, x: i64, z: i64, y: i32) -> bool {
        self.sample(&self.line(x, z), y, 0, true).open()
    }

    pub fn line(&self, x: i64, z: i64) -> CaveLine {
        CaveLine {
            tunnel: self.tunnel.sample_line(x, z),
            cross: self.cross.sample_line(x, z),
            chamber: self.chamber.sample_line(x, z),
        }
    }

    pub fn row(&self, x: i64, z: i64, low: i32, high: i32) -> [CaveLine; 16] {
        // Include the same attachment halo as full generation at both band edges.
        let low = (low - BELOW - FIRST) as usize;
        let high = (high + ABOVE - FIRST) as usize;
        let mut lines = [CaveLine::default(); 16];
        self.tunnel
            .fill_row(x, z, &mut lines, |l| &mut l.tunnel, low, high);
        self.cross
            .fill_row(x, z, &mut lines, |l| &mut l.cross, low, high);
        self.chamber
            .fill_row(x, z, &mut lines, |l| &mut l.chamber, low, high);
        lines
    }

    pub fn sample(&self, line: &CaveLine, y: i32, depth: i32, entrance: bool) -> StoneSample {
        let index = (y - FIRST) as usize;
        let tunnel = self.tunnel.sample(&line.tunnel, index);
        let cross = self.cross.sample(&line.cross, index);
        let chamber = self.chamber.sample(&line.chamber, index);
        // Two intersecting contours form continuous curving passages. Their
        // intersections with the chamber field open into taller rooms. A thin
        // surface seal prevents draining the ocean and keeps the spawn dry.
        let lid =
            (1.0 - (depth as f32 / 13.0).clamp(0.0, 1.0)) * if entrance { 0.08 } else { 0.72 };
        StoneSample::classify(tunnel, cross, chamber, lid, entrance || depth >= 4)
    }

    /// Below the surface seal the entire lane uses the same cave thresholds.
    pub fn deep_samples(&self, line: &CaveLine, start: usize, end: usize) -> [StoneSample; HEIGHT] {
        let tunnel = self.tunnel.expand(&line.tunnel, start, end);
        let cross = self.cross.expand(&line.cross, start, end);
        let chamber = self.chamber.expand(&line.chamber, start, end);
        let mut samples = [StoneSample(0); HEIGHT];
        for i in start..end {
            samples[i] = StoneSample::classify(tunnel[i], cross[i], chamber[i], 0., true);
        }
        samples
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_and_scalar_cave_fields_match_at_every_depth() {
        let huge = BigInt::from(1) << 207usize;
        for origin in [BigInt::from(0), BigInt::from(-128), huge.clone(), -huge] {
            let caves = Caves::new(113, &origin);
            for (x, z) in [(-81, 97), (0, 0), (127, -255)] {
                let line = caves.line(x, z);
                for end in [0, 31, 164, HEIGHT] {
                    let batch = caves.deep_samples(&line, 0, end);
                    for (i, &sample) in batch.iter().take(end).enumerate() {
                        assert_eq!(sample, caves.sample(&line, FIRST + i as i32, 13, false));
                    }
                }
            }
        }
    }

    #[test]
    fn horizontal_batches_match_individual_samples_across_lattice_boundaries() {
        let caves = Caves::new(113, &-(BigInt::from(1) << 207usize));
        for x in [-85, -64, -38, -1, 30, 67, i64::from(i32::MAX) * 16] {
            for z in [-79, 0, 56] {
                let row = caves.row(x, z, super::super::MIN, super::super::MAX);
                for (dx, lane) in row.iter().enumerate() {
                    let scalar = caves.line(x + dx as i64, z);
                    assert_eq!(lane.tunnel, scalar.tunnel);
                    assert_eq!(lane.cross, scalar.cross);
                    assert_eq!(lane.chamber, scalar.chamber);
                }
            }
        }
    }
}
