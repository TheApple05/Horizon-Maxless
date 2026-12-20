use super::{
    Buffer, SECTION_GRID, Terrain,
    land::{Land, SkyLayer},
    materials::{Biome, Block, Tree},
    noise::{at, mix},
};

pub(super) fn ruin_anchor(seed: u64, gx: i64, gz: i64) -> Option<(i64, i64, u64)> {
    let h = at(seed ^ 4099, gx, gz);
    h.is_multiple_of(4).then(|| {
        (
            gx * 72 + ((h >> 9) % 72) as i64,
            gz * 72 + ((h >> 30) % 72) as i64,
            h,
        )
    })
}

impl Terrain {
    /// Candidate anchors in the halo write only the part of a feature inside
    /// this column. Nothing mutates a neighbor, even when workers race.
    pub(super) fn features(
        &self,
        buf: &mut Buffer,
        layer: Option<SkyLayer>,
        spring: Option<[i32; 3]>,
    ) {
        let seed = layer.map_or(self.seed, |l| l.seed);
        for gz in (buf.z - 3).div_euclid(9)..=(buf.z + 18).div_euclid(9) {
            for gx in (buf.x - 3).div_euclid(9)..=(buf.x + 18).div_euclid(9) {
                let h = at(seed ^ 3803, gx, gz);
                let x = gx * 9 + (h % 9) as i64;
                let z = gz * 9 + ((h >> 12) % 9) as i64;
                if !buf.near(x, z, 3)
                    || (x.unsigned_abs().max(z.unsigned_abs()) < 8 && layer.is_none())
                    || spring.is_some_and(|[sx, _, sz]| {
                        // Keep the full crown (up to three blocks wide on
                        // each side) out of the hot bank, even across columns.
                        (x - i64::from(sx)).abs() <= 8 && (z - i64::from(sz)).abs() <= 8
                    })
                {
                    continue;
                }
                let Some(land) = self.land_at(layer, x, z) else {
                    continue;
                };
                // A spruce reaches eleven blocks above the ground. Trees
                // start one block above it, including when clipped to a slab.
                if land.top + 11 < buf.layout.min_y()
                    || land.top + 1 >= buf.layout.max_y()
                    || !self.fertile(land, layer, x, z)
                {
                    continue;
                }
                let threshold = match land.biome {
                    Biome::Forest | Biome::Birch => 83,
                    Biome::Taiga => 72,
                    Biome::Meadow => 11,
                    Biome::Plains => 8,
                    _ => 0,
                };
                if (h >> 24) % 100 >= threshold {
                    continue;
                }
                let species = match land.biome {
                    Biome::Taiga => Tree::Spruce,
                    Biome::Birch => Tree::Birch,
                    _ if h.is_multiple_of(6) => Tree::Birch,
                    _ => Tree::Oak,
                };
                self.tree(buf, x, land.top + 1, z, species, h);
            }
        }

        if !self.structures {
            return;
        }
        // A roofless, moss-weathered stone gate with remnants of the two
        // side walls. All four corners need stable, nearly level ground.
        for gz in (buf.z - 4).div_euclid(72)..=(buf.z + 19).div_euclid(72) {
            for gx in (buf.x - 4).div_euclid(72)..=(buf.x + 19).div_euclid(72) {
                let Some((x, z, h)) = ruin_anchor(seed, gx, gz) else {
                    continue;
                };
                if !buf.near(x, z, 4)
                    || (layer.is_none() && x.unsigned_abs().max(z.unsigned_abs()) < 12)
                {
                    continue;
                }
                let Some(land) = self.land_at(layer, x, z) else {
                    continue;
                };
                // Clip by the gate's full vertical footprint. Its anchor
                // and the four supports can all be outside this slice.
                if land.top + 4 < buf.layout.min_y()
                    || land.top - 2 >= buf.layout.max_y()
                    || !self.fertile(land, layer, x, z)
                {
                    continue;
                }
                let stable = [(-3, -3), (-3, 3), (3, -3), (3, 3)]
                    .into_iter()
                    .all(|(dx, dz)| {
                        self.land_at(layer, x + dx, z + dz).is_some_and(|p| {
                            (p.top - land.top).abs() <= 2 && self.fertile(p, layer, x + dx, z + dz)
                        })
                    });
                if stable {
                    self.ruin(buf, x, land.top, z, h);
                }
            }
        }
    }

    fn fertile(&self, land: Land, layer: Option<SkyLayer>, x: i64, z: i64) -> bool {
        if !matches!(land.skin, Block::Grass | Block::Podzol)
            || land.top <= self.floor
            || land.top + 1 >= self.ceiling
        {
            return false;
        }
        if layer.is_some() || !self.entrances(land, x, z) {
            return true;
        }
        // Even the highest ruin corner is within four blocks of the
        // slice. The cave halo includes both it and the lowest tree root.
        debug_assert!((super::caves::FIRST..=super::caves::LAST).contains(&land.top));
        !self.caves().open_at_surface(x, z, land.top)
    }

    fn tree(&self, buf: &mut Buffer, x: i64, base: i32, z: i64, species: Tree, h: u64) {
        let height = match species {
            Tree::Spruce => 7 + (h % 4) as i32,
            Tree::Birch => 5 + (h % 3) as i32,
            Tree::Oak => 4 + (h % 3) as i32,
        };
        let crown_y = base + height - 1;
        for dy in -5_i32..=2 {
            let radius: i32 = match species {
                Tree::Spruce => match dy {
                    1 => 0,
                    0 | -1 | -3 => 1,
                    -2 | -4 => 2,
                    -5 if height >= 9 => 3,
                    _ => continue,
                },
                Tree::Birch | Tree::Oak => match dy {
                    2 => 1,
                    1 => 1,
                    0 | -1 => 2,
                    -2 if height >= 6 => 2,
                    _ => continue,
                },
            };
            for dz in -radius..=radius {
                for dx in -radius..=radius {
                    let gx = x + i64::from(dx);
                    let gz = z + i64::from(dz);
                    let corner = dx != 0 && dz != 0 && dx.abs() == radius && dz.abs() == radius;
                    if corner && (dy > 0 || at(h ^ dy as u64, gx, gz) & 1 != 0) {
                        continue;
                    }
                    let Some(i) = buf.index(gx, crown_y + dy, gz) else {
                        continue;
                    };
                    let current = self.mat.state(buf.blocks[i]);
                    if current == self.mat.id(Block::Air) || self.is_plant(current) {
                        buf.blocks[i] = species.leaf_token(dx.abs() + dz.abs() + dy.max(0));
                    }
                }
            }
        }
        for y in base..base + height {
            if let Some(i) = buf.index(x, y, z) {
                buf.blocks[i] = species.trunk().token();
            }
        }
    }

    pub(super) fn is_plant(&self, id: u32) -> bool {
        [
            Block::ShortGrass,
            Block::Fern,
            Block::Poppy,
            Block::Dandelion,
            Block::Cornflower,
            Block::OxeyeDaisy,
        ]
        .into_iter()
        .any(|b| self.mat.id(b) == id)
    }

    pub(super) fn stops_generated_sky(&self, above: u32, below: u32) -> bool {
        // An empty End portal frame has a full lower face and an open upper
        // face. A descending ray can enter it, but cannot leave below it.
        let frame = |id| {
            [
                Block::FrameNorth,
                Block::FrameSouth,
                Block::FrameEast,
                Block::FrameWest,
            ]
            .into_iter()
            .any(|f| id == self.mat.id(f))
        };
        (!self.transmits_sky(below) && !frame(below)) || (above != 0 && frame(above))
    }

    fn transmits_sky(&self, id: u32) -> bool {
        id == self.mat.id(Block::Air)
            || self.is_plant(id)
            || [
                Block::Cluster,
                Block::Mushroom,
                Block::Root,
                Block::BerryVine,
                Block::Vine,
                Block::VineBody,
                Block::Lichen,
                Block::Carpet,
                Block::Azalea,
                Block::Bloom,
                Block::SpikeUp,
                Block::SpikeDown,
            ]
            .into_iter()
            .any(|plant| self.mat.id(plant) == id)
    }

    fn ruin(&self, buf: &mut Buffer, x: i64, base: i32, z: i64, hash: u64) {
        for dz in -3_i32..=3 {
            for dx in -3_i32..=3 {
                let (u, v) = if hash & 16 == 0 { (dz, dx) } else { (dx, dz) };
                let (gx, gz) = (x + i64::from(dx), z + i64::from(dz));
                let weather = at(hash, gx, gz);
                let gatepost = v == -2 && u.abs() == 2;
                let wall = u.abs() == 3 && v >= -1 && !weather.is_multiple_of(4);
                let vault = v == -2 && u.abs() < 2;
                if gatepost || wall || vault || (v.abs() <= 2 && u.abs() <= 2 && weather & 3 == 0) {
                    let height = if gatepost {
                        4
                    } else if wall {
                        1 + (weather % 3) as i32
                    } else {
                        0
                    };
                    for dy in -2..=height {
                        if let Some(i) = buf.index(gx, base + dy, gz) {
                            let stone = match mix(weather ^ dy as u64) % 7 {
                                0 | 1 => Block::MossyBricks,
                                2 => Block::Cobble,
                                _ => Block::Bricks,
                            };
                            buf.blocks[i] = stone.token();
                        }
                    }
                    if vault && let Some(i) = buf.index(gx, base + 4, gz) {
                        buf.blocks[i] = Block::MossyBricks.token();
                    }
                }
            }
        }
    }

    /// Hollow geodes can intersect existing cave passages. A narrow fracture
    /// opens the shell on one side; floor crystals always point upward.
    pub(super) fn geodes(&self, buf: &mut Buffer, low: i32, high: i32) {
        let deposits = self.deposits();
        for (i, &seed) in deposits.geode_seeds.iter().enumerate() {
            for gz in (buf.z - 8).div_euclid(64)..=(buf.z + 23).div_euclid(64) {
                for gx in (buf.x - 8).div_euclid(64)..=(buf.x + 23).div_euclid(64) {
                    let h = at(seed, gx, gz);
                    if !h.is_multiple_of(5) {
                        continue;
                    }
                    let x = gx * 64 + ((h >> 6) & 63) as i64;
                    let z = gz * 64 + ((h >> 16) & 63) as i64;
                    let y = deposits.geode_min + i as i32 * 64 + ((h >> 26) & 63) as i32;
                    let radius: i32 = 5 + ((h >> 36) % 4) as i32;
                    if !buf.near(x, z, i64::from(radius))
                        || y + radius + super::CAVE_GROWTH < low
                        || y - radius - super::CAVE_GROWTH > high
                    {
                        continue;
                    }
                    if y + radius > super::land::mainland(self.seed, self.zero, x, z).top - 18 {
                        continue;
                    }
                    buf.clear_growth_for_geode(x, y, z, radius);
                    for dz in -radius..=radius {
                        for dx in -radius..=radius {
                            let gx = x + i64::from(dx);
                            let gz = z + i64::from(dz);
                            if !buf.near(gx, gz, 0) {
                                continue;
                            }
                            let horizontal = dx * dx + dz * dz;
                            for dy in -radius..=radius {
                                let r2 = horizontal + dy * dy;
                                if r2 > radius * radius {
                                    continue;
                                }
                                let Some(ix) = buf.index(gx, y + dy, gz) else {
                                    continue;
                                };
                                let shell = if (dx - dy).abs() <= 1 && dz > 1 {
                                    Block::Air
                                } else if r2 > (radius - 1).pow(2) {
                                    Block::Tuff
                                } else if r2 > (radius - 2).pow(2) {
                                    Block::Calcite
                                } else if r2 > (radius - 3).pow(2) {
                                    Block::Amethyst
                                } else if dy < 0
                                    && horizontal + (dy - 1).pow(2) > (radius - 3).pow(2)
                                    && !((dx - (dy - 1)).abs() <= 1 && dz > 1)
                                    && at(h, gx, gz).is_multiple_of(6)
                                {
                                    Block::Cluster
                                } else {
                                    Block::Air
                                };
                                buf.blocks[ix] = shell.token();
                                if shell == Block::Cluster {
                                    buf.growth.push(super::Growth {
                                        lane: ix % 256,
                                        anchor: y + dy - 1,
                                        tip: y + dy,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Each 16Â³ cell owns a short, slanted vein. Neighbor cells are queried
    /// when the vein crosses a face, edge or corner of the requested volume.
    pub(super) fn ores(&self, buf: &mut Buffer, cx: i32, cz: i32, low: i32, high: i32) {
        for (section, seed) in self.deposits().section_seeds.iter().copied().enumerate() {
            let y0 = SECTION_GRID + section as i32 * 16;
            if y0 + 19 < low || y0 - 3 > high {
                continue;
            }
            for uz in i64::from(cz) - 1..=i64::from(cz) + 1 {
                for ux in i64::from(cx) - 1..=i64::from(cx) + 1 {
                    let h = at(seed ^ 4751, ux, uz);
                    let x = ux * 16 + ((h >> 6) & 15) as i64;
                    let y = y0 + ((h >> 14) & 15) as i32;
                    let z = uz * 16 + ((h >> 20) & 15) as i64;
                    if !buf.near(x, z, 6) {
                        continue;
                    }
                    let ore = if y < self.zero {
                        match (h >> 32) % 21 {
                            0 => Block::Diamond,
                            1..=3 => Block::Gold,
                            4..=6 => Block::Lapis,
                            7..=10 => Block::Redstone,
                            _ => Block::Iron,
                        }
                    } else {
                        match (h >> 32) % 9 {
                            0..=3 => Block::Coal,
                            4..=6 => Block::Copper,
                            _ => Block::Iron,
                        }
                    };
                    let length = 2 + (h >> 26 & 3) as i32;
                    let step_x = (h & 1) as i64;
                    let step_z = if step_x == 0 || h & 2 != 0 { 1 } else { 0 };
                    let slope = if h & 4 == 0 { -1 } else { 1 };
                    for step in -length..=length {
                        let (a, b, c) = (
                            x + i64::from(step) * step_x,
                            y + step.div_euclid(2) * slope,
                            z + i64::from(step) * step_z,
                        );
                        for (dx, dy, dz) in [(0, 0, 0), (0, 1, 0), (1, 0, 0), (0, 0, 1)] {
                            let Some(i) = buf.index(a + dx, b + dy, c + dz) else {
                                continue;
                            };
                            let old = self.mat.state(buf.blocks[i]);
                            if [Block::Stone, Block::Deepslate, Block::Tuff, Block::Andesite]
                                .into_iter()
                                .any(|rock| old == self.mat.id(rock))
                            {
                                buf.blocks[i] = ore.token();
                            }
                        }
                    }
                }
            }
        }
    }
}
