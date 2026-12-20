use super::{
    Buffer, SECTION_GRID, Terrain,
    canopy::{Anchor, CROWN_RADIUS, Crown},
    land::{Land, SkyLayer},
    materials::Block,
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

#[derive(Clone, Copy)]
pub(super) struct Ruin {
    pub x: i64,
    pub z: i64,
    pub base: i32,
    pub layer_y: i32,
    hash: u64,
}

struct Wall {
    weather: u64,
    height: i32,
    vault: bool,
}

impl Ruin {
    fn wall(&self, x: i64, z: i64) -> Option<Wall> {
        let (dx, dz) = (x - self.x, z - self.z);
        if dx.abs() > 3 || dz.abs() > 3 {
            return None;
        }
        let (u, v) = if self.hash & 16 == 0 {
            (dz, dx)
        } else {
            (dx, dz)
        };
        let weather = at(self.hash, x, z);
        let gatepost = v == -2 && u.abs() == 2;
        let wall = u.abs() == 3 && v >= -1 && !weather.is_multiple_of(4);
        let vault = v == -2 && u.abs() < 2;
        if !(gatepost || wall || vault || (v.abs() <= 2 && u.abs() <= 2 && weather & 3 == 0)) {
            return None;
        }
        let height = if gatepost {
            4
        } else if wall {
            1 + (weather % 3) as i32
        } else {
            0
        };
        Some(Wall {
            weather,
            height,
            vault,
        })
    }

    pub(super) fn occupies(&self, x: i64, y: i32, z: i64) -> bool {
        let dy = y - self.base;
        (-2..=4).contains(&dy)
            && self
                .wall(x, z)
                .is_some_and(|w| dy <= w.height || (dy == 4 && w.vault))
    }

    fn place(&self, buf: &mut Buffer) {
        for z in self.z - 3..=self.z + 3 {
            for x in self.x - 3..=self.x + 3 {
                let Some(wall) = self.wall(x, z) else {
                    continue;
                };
                for dy in -2..=wall.height {
                    if let Some(i) = buf.index(x, self.base + dy, z) {
                        let stone = match mix(wall.weather ^ dy as u64) % 7 {
                            0 | 1 => Block::MossyBricks,
                            2 => Block::Cobble,
                            _ => Block::Bricks,
                        };
                        buf.blocks[i] = stone.token();
                    }
                }
                if wall.vault
                    && let Some(i) = buf.index(x, self.base + 4, z)
                {
                    buf.blocks[i] = Block::MossyBricks.token();
                }
            }
        }
    }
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
        for gz in Anchor::cells(buf.z, buf.z + 15) {
            for gx in Anchor::cells(buf.x, buf.x + 15) {
                let anchor = Anchor::at(seed, gx, gz);
                if buf.near(anchor.x, anchor.z, CROWN_RADIUS)
                    && let Some(crown) = self.crown(
                        anchor,
                        layer,
                        spring,
                        buf.layout.min_y(),
                        buf.layout.max_y(),
                    )
                {
                    self.tree(buf, crown);
                }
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
                if buf.near(x, z, 4)
                    && let Some(ruin) =
                        self.ruin_at(layer, (x, z, h), buf.layout.min_y(), buf.layout.max_y())
                {
                    ruin.place(buf);
                }
            }
        }
    }

    pub(super) fn ruin_at(
        &self,
        layer: Option<SkyLayer>,
        anchor: (i64, i64, u64),
        low: i32,
        end: i32,
    ) -> Option<Ruin> {
        let (x, z, hash) = anchor;
        if layer.is_none() && x.unsigned_abs().max(z.unsigned_abs()) < 12 {
            return None;
        }
        let land = self.land_at(layer, x, z)?;
        // The lintel and the foundations can cross a slice without the site.
        if land.top + 4 < low || land.top - 2 >= end || !self.fertile(land, layer, x, z) {
            return None;
        }
        let stable = [(-3, -3), (-3, 3), (3, -3), (3, 3)]
            .into_iter()
            .all(|(dx, dz)| {
                self.land_at(layer, x + dx, z + dz).is_some_and(|p| {
                    (p.top - land.top).abs() <= 2 && self.fertile(p, layer, x + dx, z + dz)
                })
            });
        stable.then_some(Ruin {
            x,
            z,
            hash,
            base: land.top,
            layer_y: layer.map_or(i32::MIN, |l| l.datum),
        })
    }

    pub(super) fn fertile(&self, land: Land, layer: Option<SkyLayer>, x: i64, z: i64) -> bool {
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

    fn tree(&self, buf: &mut Buffer, crown: Crown) {
        let Crown {
            anchor: Anchor { x, z, .. },
            base,
            height,
            species,
            ..
        } = crown;
        let crown_y = base + height - 1;
        for dy in -5_i32..=2 {
            let Some(radius) = crown.radius(dy) else {
                continue;
            };
            for dz in -radius..=radius {
                for dx in -radius..=radius {
                    let gx = x + i64::from(dx);
                    let gz = z + i64::from(dz);
                    if !crown.keeps_leaf(dx, dz, dy, radius) {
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
