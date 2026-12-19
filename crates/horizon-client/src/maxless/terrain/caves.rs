use super::noise::{altitude_seed, blend, noise, smooth, split};
use num_bigint::BigInt;

/// Extra samples serve the floor immediately below the resident window. The
/// same cave floor must produce the same decoration after a window shift.
pub const FIRST: i32 = -80;
pub const LAST: i32 = 320;
const HEIGHT: usize = (LAST - FIRST + 1) as usize;
const MAX_ROWS: usize = 15;

struct Axis {
    seeds: Vec<u64>,
    lookup: [(usize, f32); HEIGHT],
    horizontal: i64,
}

impl Axis {
    fn new(seed: u64, origin: &BigInt, vertical: i32, horizontal: i64) -> Self {
        let (start, rem) = split(&(origin + FIRST), vertical);
        let rows = (rem + LAST - FIRST) / vertical + 2;
        debug_assert!(rows as usize <= MAX_ROWS);
        let seeds = (0..rows)
            .map(|i| altitude_seed(seed, &(&start + i)))
            .collect();
        let lookup = std::array::from_fn(|i| {
            let offset = rem + i as i32;
            (
                (offset / vertical) as usize,
                smooth((offset % vertical) as f32 / vertical as f32),
            )
        });
        Self {
            seeds,
            lookup,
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

    #[inline]
    fn sample(&self, line: &[f32; MAX_ROWS], index: usize) -> f32 {
        let (i, fraction) = self.lookup[index];
        blend(line[i], line[i + 1], fraction)
    }
}

pub struct Caves {
    tunnel: Axis,
    cross: Axis,
    chamber: Axis,
}
pub struct CaveLine {
    tunnel: [f32; MAX_ROWS],
    cross: [f32; MAX_ROWS],
    chamber: [f32; MAX_ROWS],
}

pub struct StoneSample {
    pub open: bool,
    pub lush: bool,
    pub band: f32,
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
        self.sample(&self.line(x, z), y, 0, true).open
    }

    pub fn line(&self, x: i64, z: i64) -> CaveLine {
        CaveLine {
            tunnel: self.tunnel.sample_line(x, z),
            cross: self.cross.sample_line(x, z),
            chamber: self.chamber.sample_line(x, z),
        }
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
        let open = (entrance || depth >= 4)
            && ((tunnel.abs() + lid < 0.15 + 0.04 * chamber && cross.abs() + lid < 0.33)
                || chamber > 0.46 + lid);
        StoneSample {
            open,
            lush: chamber > 0.43,
            band: tunnel + 0.45 * cross,
        }
    }
}
