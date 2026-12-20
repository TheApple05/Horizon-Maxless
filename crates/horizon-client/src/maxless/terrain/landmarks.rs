//! Mainland landmarks. Their small footprints each fit a single horizontal
//! column; every write still clips to the requested vertical band.
use super::{
    Block, Buffer, Terrain, at, features::ruin_anchor, land::SEA, mainland, mix, terrain_seed,
};

// Even the shallowest continental sea floor is above the vault. The room and
// its lava basin fit between the most restrictive allowed caps (0 and 128).
const FRAME_Y: i32 = 12;

fn stronghold(seed: u64, quadrant: u64) -> [i32; 3] {
    let h = mix(seed ^ 0xe35a_2b87_1c64_90df ^ quadrant);
    let x = (25 + (h % 24) as i32) * 16 + 8;
    let z = (25 + ((h >> 32) % 24) as i32) * 16 + 8;
    [
        if quadrant & 1 == 0 { x } else { -x },
        FRAME_Y,
        if quadrant & 2 == 0 { z } else { -z },
    ]
}

/// Absolute center of the nearest mainland End portal ring. Callers consult
/// this locator only in a Maxless Overworld with structures enabled.
pub fn nearest_stronghold(seed: i64, x: i32, z: i32) -> [i32; 3] {
    let seed = terrain_seed(seed);
    (0..4)
        .map(|q| stronghold(seed, q))
        .min_by_key(|[cx, _, cz]| {
            (i128::from(*cx) - i128::from(x)).pow(2) + (i128::from(*cz) - i128::from(z)).pow(2)
        })
        .expect("four strongholds")
}

/// Project the fixed ring into a local Y for Eye of Ender flight.
/// A target outside the current window only needs a direction.
pub fn stronghold_eye(
    seed: i64,
    frame: &crate::maxless::Window,
    x: i32,
    z: i32,
) -> Option<[i32; 3]> {
    if !frame.settings.structures {
        return None;
    }
    let [x, y, z] = nearest_stronghold(seed, x, z);
    Some([x, super::local(&y.into(), &frame.origin), z])
}

/// Absolute position of a bucketable surface lava source near the meadow.
pub fn lava_spring(seed: i64) -> [i32; 3] {
    spring_site(terrain_seed(seed))
}

fn spring_site(seed: u64) -> [i32; 3] {
    // Walk 12 × 12 chunk centers in a seed-dependent permutation. Prefer
    // dry, nearly level ground outside the spawn clearing. The fallback
    // chooses the gentlest site and raises the stone lip above sea level.
    let start = (mix(seed ^ 0x5d71_c8ab) % 144) as i32;
    let mut best = None;
    for i in 0..144 {
        let n = (start + i * 17) % 144;
        let x = (n % 12 - 6) * 16 + 8;
        let z = (n / 12 - 6) * 16 + 8;
        if x.abs().max(z.abs()) < 24 || near_gate(seed, i64::from(x), i64::from(z)) {
            continue;
        }
        let mut min = i32::MAX;
        let mut max = i32::MIN;
        for (dx, dz) in [(0, 0), (-4, -3), (4, -3), (-4, 3), (4, 3)] {
            let top = mainland(seed, 0, i64::from(x + dx), i64::from(z + dz)).top;
            min = min.min(top);
            max = max.max(top);
        }
        let score = (SEA + 4 - min).max(0) * 8 + (max - 105).max(0) * 8 + max - min;
        let site = [x, min.clamp(SEA + 3, 104) - 1, z];
        if score <= 2 && x.abs().max(z.abs()) >= 40 {
            return site;
        }
        if best.is_none_or(|(quality, _)| score < quality) {
            best = Some((score, site));
        }
    }
    // A gate anchor can exclude at most one chunk center per 72 × 72
    // cell, leaving many of the 144 candidates available on every seed.
    best.expect("a spring site outside the ruins").1
}

fn near_gate(seed: u64, x: i64, z: i64) -> bool {
    for gz in (z - 7).div_euclid(72)..=(z + 7).div_euclid(72) {
        for gx in (x - 7).div_euclid(72)..=(x + 7).div_euclid(72) {
            if ruin_anchor(seed, gx, gz)
                .is_some_and(|(rx, rz, _)| (rx - x).abs() <= 7 && (rz - z).abs() <= 7)
            {
                return true;
            }
        }
    }
    false
}

/// One vertical cut through the spring, shared by native blocks and the
/// distant mesh. A low surrounding column supports the outcrop down to its
/// existing ground; a higher one is cut back to the exposed lip.
#[derive(Clone, Copy)]
pub(super) struct SpringLane {
    pub(super) base: i32,
    pub(super) top: i32,
    pub(super) rim: Block,
    pub(super) surface: Block,
}

impl SpringLane {
    pub(super) fn at([x, y, z]: [i32; 3], wx: i32, wz: i32) -> Option<Self> {
        let (dx, dz) = (wx - x, wz - z);
        let radius = dx * dx + 2 * dz * dz;
        if radius > 16 {
            return None;
        }
        let wet = radius <= 6 && (dx, dz) != (-2, 1);
        let top = y + i32::from(!wet && (dx + 2 * dz).rem_euclid(5) == 0);
        let rim = match (dx - 3 * dz).rem_euclid(7) {
            0 | 1 => Block::Basalt,
            2 => Block::Andesite,
            _ => Block::Tuff,
        };
        Some(Self {
            base: y - 2,
            top,
            rim,
            surface: if wet { Block::Lava } else { rim },
        })
    }
}

impl Terrain {
    pub(super) fn spring_in(&self, cx: i32, cz: i32) -> Option<[i32; 3]> {
        if !(-6..6).contains(&cx) || !(-6..6).contains(&cz) {
            return None;
        }
        let [x, y, z] = *self.spring.get_or_init(|| spring_site(self.seed));
        (x >> 4 == cx && z >> 4 == cz).then_some([x, self.zero + y, z])
    }

    pub(super) fn carve_spring(&self, buf: &mut Buffer, site: [i32; 3]) {
        let [x, _, z] = site;
        for dz in -3_i32..=3 {
            for dx in -4_i32..=4 {
                let gx = x + dx;
                let gz = z + dz;
                let Some(lane) = SpringLane::at(site, gx, gz) else {
                    continue;
                };
                let natural = self.surface(gx, gz);
                let low = lane.base.min(natural).max(buf.layout.min_y());
                let high = (natural.max(lane.top) + 1).min(buf.layout.max_y() - 1);
                for at in low..=high {
                    let block = if at > lane.top {
                        Block::Air
                    } else if at == lane.top {
                        lane.surface
                    } else {
                        lane.rim
                    };
                    if let Some(i) = buf.index(i64::from(gx), at, i64::from(gz)) {
                        buf.blocks[i] = block.token();
                    }
                }
            }
        }
    }

    pub(super) fn portal_room(&self, buf: &mut Buffer, cx: i32, cz: i32) {
        let y = self.zero + FRAME_Y;
        if y + 4 < buf.layout.min_y() || y - 3 >= buf.layout.max_y() {
            return;
        }
        let q = u64::from(cx < 0) | (u64::from(cz < 0) << 1);
        let [x, _, z] = stronghold(self.seed, q);
        if (x >> 4, z >> 4) != (cx, cz) {
            return;
        }
        for dz in -6_i32..=6 {
            for dx in -5_i32..=5 {
                let (ax, az) = (dx.abs(), dz.abs());
                if ax == 5 && az >= 5 {
                    continue;
                }
                // The vault rises over the center aisle. Its door and the
                // two recessed side bays are carved together with the shell.
                let roof = if ax >= 4 {
                    2
                } else if ax == 3 {
                    3
                } else {
                    4
                };
                let masonry = at(self.seed, i64::from(x + dx), i64::from(z + dz));
                for dy in -3..=roof {
                    let Some(i) = buf.index(i64::from(x + dx), y + dy, i64::from(z + dz)) else {
                        continue;
                    };
                    let wall = ax == 5 || az == 6 || (ax == 4 && az >= 5);
                    let pier = ax == 4 && az == 3;
                    let door = dz == 6 && ax <= 1 && (-1..=1).contains(&dy);
                    let basin = ax <= 1 && az <= 1;
                    let ring = (ax == 2 && az <= 1) || (az == 2 && ax <= 1);
                    let state = if door {
                        Block::Air
                    } else if dy == 0 && ring {
                        match (dx, dz) {
                            (-2, _) => Block::FrameEast,
                            (2, _) => Block::FrameWest,
                            (_, -2) => Block::FrameSouth,
                            _ => Block::FrameNorth,
                        }
                    } else if dy == -2 && basin {
                        Block::Lava
                    } else if dy <= -2 || dy == roof || wall || pier || (dy == -1 && ring) {
                        if (pier && dy == 1) || (dz == 6 && dx == 0 && dy == 2) {
                            Block::Chiseled
                        } else {
                            match mix(masonry ^ dy as u64) % 11 {
                                0 => Block::MossyBricks,
                                1 | 2 => Block::Cracked,
                                _ => Block::Bricks,
                            }
                        }
                    } else {
                        Block::Air
                    };
                    buf.blocks[i] = state.token();
                }
            }
        }
    }
}
