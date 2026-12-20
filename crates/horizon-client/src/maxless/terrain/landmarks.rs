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
    // Each active Terrain also has a OnceLock. Share the expensive first
    // search across travel windows, sky projections, and locator calls.
    type Entry = Option<(u64, [i32; 3])>;
    static SITES: [std::sync::Mutex<Entry>; 4] = [const { std::sync::Mutex::new(None) }; 4];
    let mut slot = SITES[(seed & 3) as usize].lock().expect("spring cache");
    if let Some((key, site)) = *slot
        && key == seed
    {
        return site;
    }
    let site = choose_spring(seed);
    *slot = Some((seed, site));
    site
}

fn choose_spring(seed: u64) -> [i32; 3] {
    let start = (mix(seed ^ 0x5d71_c8ab) % 576) as i32;
    let caves = std::cell::OnceCell::new();
    // A bounded sample of the surrounding shores, outside the spawn meadow.
    // All candidates are within 261 blocks of the center.
    for i in 0..80 {
        let n = (start + i * 17) % 576;
        let x = (n % 24 - 12) * 16 + 8;
        let z = (n / 24 - 12) * 16 + 8;
        if x.abs().max(z.abs()) >= 120
            && !near_gate(seed, i64::from(x), i64::from(z))
            && let Some(y) = spring_bank(seed, x, z, &caves)
        {
            return [x, y, z];
        }
    }
    protected_spring(seed)
}

// Reject bad candidates before the full bank survey. Both the surrounding
// shore and the actual excavation need to be sound, including at chunk edges.
fn spring_bank(
    seed: u64,
    x: i32,
    z: i32,
    caves: &std::cell::OnceCell<super::caves::Caves>,
) -> Option<i32> {
    let land = |dx, dz| {
        let (x, z) = (i64::from(x + dx), i64::from(z + dz));
        if super::mainland_mouth_region(seed, x, z) {
            return None;
        }
        let top = mainland(seed, 0, x, z).top;
        (SEA + 3..=110).contains(&top).then_some(top)
    };
    let center = land(0, 0)?;
    if !(SEA + 4..=105).contains(&center) {
        return None;
    }
    let (mut low, mut high) = (center, center);
    for (dx, dz) in [(-8, -8), (8, -8), (-8, 8), (8, 8)] {
        let h = land(dx, dz)?;
        low = low.min(h);
        high = high.max(h);
    }
    if high - low > 4 {
        return None;
    }

    let mut core = [[0; 9]; 7];
    let (mut core_low, mut core_high) = (center, center);
    let mut north = [0; 17];
    for dz in -8_i32..=8 {
        let mut west = None;
        for dx in -8_i32..=8 {
            let h = land(dx, dz)?;
            let previous = &mut north[(dx + 8) as usize];
            if dz > -8 && h.abs_diff(*previous) > 1 || west.is_some_and(|w| h.abs_diff(w) > 1) {
                return None;
            }
            *previous = h;
            west = Some(h);
            low = low.min(h);
            high = high.max(h);
            if dx.abs() <= 4 && dz.abs() <= 3 {
                core[(dz + 3) as usize][(dx + 4) as usize] = h;
                core_low = core_low.min(h);
                core_high = core_high.max(h);
            }
            if high - low > 4 || core_high - core_low > 2 {
                return None;
            }
        }
    }

    let y = core_low - 1;
    let caves = caves.get_or_init(|| super::caves::Caves::new(seed, &0.into()));
    for (dz, heights) in core.iter().enumerate() {
        let row = caves.row(i64::from(x - 4), i64::from(z - 3) + dz as i64, y - 5, y);
        for (lane, &top) in row.iter().zip(heights) {
            if (y - 5..=y).any(|at| caves.sample(lane, at, top - at, false).open()) {
                return None;
            }
        }
    }
    Some(y)
}

fn protected_spring(seed: u64) -> [i32; 3] {
    // For ocean or mountainous starts, recess the pool into the protected
    // dry turf. The banks and the inward approach stay inside the cave seal.
    let mut best = None;
    for (x, z) in [(-8, -19), (8, -19), (-8, 19), (8, 19), (19, 7), (19, 19)] {
        if near_gate(seed, x, z) {
            continue;
        }
        let mut low = i32::MAX;
        let mut high = i32::MIN;
        for dz in -2..=2 {
            for dx in -3..=3 {
                let h = mainland(seed, 0, x + dx, z + dz).top;
                low = low.min(h);
                high = high.max(h);
            }
        }
        let quality = ((SEA + 3 - low).max(0), high - low, at(seed, x, z));
        if best.is_none_or(|(score, _)| quality < score) {
            best = Some((quality, [x as i32, low - 1, z as i32]));
        }
    }
    // The last two placements share one 72×72 gate cell, but their disjoint
    // Z intervals cannot both intersect its single anchor.
    best.expect("protected spring outside the ruins").1
}

fn near_gate(seed: u64, x: i64, z: i64) -> bool {
    // The pool reaches three blocks in X and two in Z. The gate reaches three.
    for gz in (z - 5).div_euclid(72)..=(z + 5).div_euclid(72) {
        for gx in (x - 6).div_euclid(72)..=(x + 6).div_euclid(72) {
            if ruin_anchor(seed, gx, gz)
                .is_some_and(|(rx, rz, _)| (rx - x).abs() <= 6 && (rz - z).abs() <= 5)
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
    pub(super) fn at([x, y, z]: [i32; 3], wx: i32, wz: i32, natural: i32) -> Option<Self> {
        let (dx, dz) = (wx - x, wz - z);
        let radius = dx * dx + 2 * dz * dz;
        if radius >= 16 {
            return None;
        }
        let wet = radius <= 6 && (dx, dz) != (-2, 1);
        let top = if wet { y } else { natural.clamp(y + 1, y + 2) };
        let rim = match (dx - 3 * dz).rem_euclid(7) {
            0 | 1 => Block::Basalt,
            2 => Block::Andesite,
            _ => Block::Tuff,
        };
        Some(Self {
            // Even on a small spawn island the player can safely excavate
            // the basin without immediately breaching a cavern below it.
            base: y - 5,
            top,
            rim,
            surface: if wet { Block::Lava } else { rim },
        })
    }
}

impl Terrain {
    pub(super) fn spring_near(&self, cx: i32, cz: i32) -> Option<[i32; 3]> {
        if !(-13..13).contains(&cx) || !(-13..13).contains(&cz) {
            return None;
        }
        let [x, y, z] = *self.spring.get_or_init(|| spring_site(self.seed));
        ((x >> 4).abs_diff(cx) <= 1 && (z >> 4).abs_diff(cz) <= 1).then_some([x, self.zero + y, z])
    }

    pub(super) fn carve_spring(&self, buf: &mut Buffer, site: [i32; 3]) {
        let [x, _, z] = site;
        for dz in -2_i32..=2 {
            for dx in -3_i32..=3 {
                let gx = x + dx;
                let gz = z + dz;
                let natural = self.surface(gx, gz);
                let Some(lane) = SpringLane::at(site, gx, gz, natural) else {
                    continue;
                };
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
