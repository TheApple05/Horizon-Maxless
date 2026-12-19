use super::materials::{Biome, Block};
use super::noise::{at, blend, mix, noise, smooth, unit};

pub const SEA: i32 = 62;

#[derive(Clone, Copy)]
pub struct Land {
    pub top: i32,
    pub bottom: i32,
    pub biome: Biome,
    pub skin: Block,
}

impl Land {
    pub fn block(self, y: i32, stone: Block) -> Block {
        match self.top - y {
            0 => self.skin,
            1..=3 => match self.skin {
                Block::Grass | Block::Podzol | Block::Moss => Block::Dirt,
                Block::Sand => Block::Sandstone,
                Block::Snow => {
                    if y == self.top - 1 {
                        Block::Snow
                    } else {
                        stone
                    }
                }
                _ => stone,
            },
            _ => stone,
        }
    }
}

/// A single continental surface with low coastal flats, wooded foothills and
/// a ridged alpine belt. Climate and relief vary on different scales.
pub fn mainland(seed: u64, zero: i32, x: i64, z: i64) -> Land {
    let continent = noise(seed ^ 11, x, z, 290);
    let hills = noise(seed ^ 23, x, z, 81);
    let crags = noise(seed ^ 37, x, z, 29);
    let ridge = 1.0 - noise(seed ^ 41, x, z, 136).abs();
    let uplift = smooth((noise(seed ^ 53, x, z, 348) + 0.32) * 1.55);
    let climate = noise(seed ^ 71, x, z, 175);
    let highland = uplift * ridge.powi(3) * (41.0 + 24.0 * hills);
    let relief = 69.0 + continent * 37.0 + hills * 11.0 + crags * 3.3 + highland;
    let watercourse = (noise(seed ^ 79, x, z, 189) + 0.18 * noise(seed ^ 83, x, z, 61)).abs();
    let valley = smooth((0.18 - watercourse) / 0.14) * (1.0 - smooth(highland / 48.0));
    let relief = blend(relief, relief.min(SEA as f32 - 3.0 + 1.8 * crags), valley);
    // Preserve a gently sloping, dry arrival site. Distance is bounded before
    // converting to float, so extreme X/Z never overflow.
    let distance = x.unsigned_abs().max(z.unsigned_abs()).min(96) as f32;
    let top = blend(76.0 + hills * 2.5, relief, smooth((distance - 10.0) / 78.0)).round() as i32;
    let (biome, skin) = if top < SEA - 3 {
        (
            Biome::Ocean,
            if crags > 0.40 {
                Block::Gravel
            } else {
                Block::Sand
            },
        )
    } else if top <= SEA + 2 {
        (Biome::Beach, Block::Sand)
    } else if top >= 128 + (hills * 6.0) as i32 {
        (Biome::Peaks, Block::Snow)
    } else if top >= 115 && ridge > 0.82 {
        (Biome::Stony, Block::Stone)
    } else if climate < -0.38 {
        (
            Biome::Taiga,
            if crags > 0.32 {
                Block::Podzol
            } else {
                Block::Grass
            },
        )
    } else if hills > 0.37 && climate > -0.05 {
        (Biome::Birch, Block::Grass)
    } else if climate > 0.18 {
        (Biome::Forest, Block::Grass)
    } else if top > 85 || hills > 0.09 {
        (Biome::Meadow, Block::Grass)
    } else {
        (Biome::Plains, Block::Grass)
    };
    Land {
        top: zero + top,
        bottom: -2_000_000,
        biome,
        skin,
    }
}

#[derive(Clone, Copy)]
pub struct SkyLayer {
    pub seed: u64,
    pub datum: i32,
    pub first: bool,
    pub spacing: i32,
}

impl SkyLayer {
    /// Islands stay inside their potential footprint cell. Jittered centers,
    /// rotated silhouettes, erosion and narrow hanging keels vary per island.
    /// No search for an island's top or bottom is needed after a teleport.
    pub fn land(self, x: i64, z: i64) -> Option<Land> {
        // No first-tier island directly over the arrival meadow.
        if self.first && x.unsigned_abs().max(z.unsigned_abs()) < 48 {
            return None;
        }
        const CELL: i64 = 160;
        // Slowly warp the placement grid to avoid long straight lanes of empty
        // sky between rows. Neighbor samples still share lattice coordinates.
        let shifted_x = x
            + (self.seed % CELL as u64) as i64
            + (42.0 * noise(self.seed ^ 197, x, z, 213)) as i64;
        let shifted_z = z
            + ((self.seed >> 24) % CELL as u64) as i64
            + (46.0 * noise(self.seed ^ 271, x, z, 181)) as i64;
        let h = at(
            self.seed,
            shifted_x.div_euclid(CELL),
            shifted_z.div_euclid(CELL),
        );
        if h & 15 == 0 {
            return None;
        }
        let second = mix(h);
        let third = mix(second);
        let rx = 31.0 + 32.0 * unit(h);
        let rz = 25.0 + 37.0 * unit(second);
        let margin = 79.0 - 1.17 * rx.max(rz);
        let cx = 80.0 + ((h >> 12 & 255) as f32 / 127.5 - 1.0) * margin;
        let cz = 80.0 + ((second >> 12 & 255) as f32 / 127.5 - 1.0) * margin;
        let dx = shifted_x.rem_euclid(CELL) as f32 - cx;
        let dz = shifted_z.rem_euclid(CELL) as f32 - cz;
        let (s, c) = match h & 3 {
            0 => (0.0, 1.0),
            1 => (0.6, 0.8),
            2 => (-0.6, 0.8),
            _ => (0.8, 0.6),
        };
        let (dx, dz) = ((c * dx + s * dz) / rx, (c * dz - s * dx) / rz);
        let radius = dx * dx + dz * dz;
        if radius > 1.35 {
            return None;
        }
        let erosion = noise(self.seed ^ 293, x, z, 27);
        let spine = noise(self.seed ^ 983, x, z, 51);
        let mut inside = 1.0 - radius + erosion * 0.23 + spine * 0.11;
        if self.first {
            let distance = x.unsigned_abs().max(z.unsigned_abs()).min(112) as f32;
            inside -= 1.4 * (1.0 - smooth((distance - 48.0) / 64.0));
        }
        if inside <= 0.0 {
            return None;
        }
        let relief = (self.spacing as f32 / 240.0).clamp(0.55, 1.0);
        let spread = (self.spacing as f32 * 0.22).min(100.0);
        let mid = self.datum + ((unit(third) - 0.5) * spread + spine * 4.0) as i32;
        let top = mid
            + (relief * inside * (7.0 + unit(h.rotate_left(19)) * 13.0 + erosion * 3.0)).round()
                as i32;
        let bottom = mid
            - (relief
                * (inside.sqrt() * (11.0 + 18.0 * unit(third.rotate_left(17)))
                    + inside * (1.0 - erosion.abs()).powi(5) * 15.0)) as i32;
        let (biome, skin) = match third % 9 {
            0 | 1 => (Biome::Birch, Block::Grass),
            2 => (Biome::Taiga, Block::Podzol),
            3 if inside > 0.64 => (Biome::Stony, Block::Calcite),
            4 | 5 => (Biome::Forest, Block::Grass),
            _ => (Biome::Meadow, Block::Grass),
        };
        Some(Land {
            top,
            bottom,
            biome,
            skin,
        })
    }
}
