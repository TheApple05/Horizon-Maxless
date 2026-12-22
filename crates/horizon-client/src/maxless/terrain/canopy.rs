//! The native tree anchor and crown, shared with the far sampler.
use super::{
    BlockStateId, Column, MIN, Rows, Span, Spans, Surface, Terrain,
    features::{Ruin, ruin_anchor},
    land::SkyLayer,
    materials::{Biome, Block, Tree},
    noise::at,
};

use smallvec::SmallVec;

const TREE_GRID: i64 = 9;
pub(super) const CROWN_RADIUS: i64 = 3;

#[derive(Clone, Copy)]
pub(super) struct Anchor {
    pub x: i64,
    pub z: i64,
    hash: u64,
}

impl Anchor {
    /// Anchor cells that can put at least one leaf in this inclusive interval.
    pub fn cells(first: i64, last: i64) -> std::ops::RangeInclusive<i64> {
        (first - CROWN_RADIUS).div_euclid(TREE_GRID)..=(last + CROWN_RADIUS).div_euclid(TREE_GRID)
    }

    pub fn at(seed: u64, gx: i64, gz: i64) -> Self {
        let hash = at(seed ^ 3803, gx, gz);
        Self {
            x: gx * TREE_GRID + (hash % TREE_GRID as u64) as i64,
            z: gz * TREE_GRID + ((hash >> 12) % TREE_GRID as u64) as i64,
            hash,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Crown {
    pub anchor: Anchor,
    pub base: i32,
    pub height: i32,
    pub species: Tree,
    biome: Biome,
    layer_y: i32,
}

impl Crown {
    #[inline]
    pub fn radius(self, dy: i32) -> Option<i32> {
        match self.species {
            Tree::Spruce => match dy {
                1 => Some(0),
                0 | -1 | -3 => Some(1),
                -2 | -4 => Some(2),
                -5 if self.height >= 9 => Some(3),
                _ => None,
            },
            Tree::Birch | Tree::Oak => match dy {
                2 | 1 => Some(1),
                0 | -1 => Some(2),
                -2 if self.height >= 6 => Some(2),
                _ => None,
            },
        }
    }

    #[inline]
    pub fn keeps_leaf(self, dx: i32, dz: i32, dy: i32, radius: i32) -> bool {
        let corner = dx != 0 && dz != 0 && dx.abs() == radius && dz.abs() == radius;
        !corner
            || (dy <= 0
                && at(
                    self.anchor.hash ^ dy as u64,
                    self.anchor.x + i64::from(dx),
                    self.anchor.z + i64::from(dz),
                ) & 1
                    == 0)
    }
}

impl Terrain {
    pub(super) fn crown(
        &self,
        anchor: Anchor,
        layer: Option<SkyLayer>,
        spring: Option<[i32; 3]>,
        low: i32,
        end: i32,
    ) -> Option<Crown> {
        let Anchor { x, z, hash } = anchor;
        let chance = (hash >> 24) % 100;
        if chance >= 83
            || (layer.is_none() && x.unsigned_abs().max(z.unsigned_abs()) < 8)
            || spring.is_some_and(|[sx, _, sz]| {
                (x - i64::from(sx)).abs() <= 8 && (z - i64::from(sz)).abs() <= 8
            })
        {
            return None;
        }
        let land = self.land_at(layer, x, z)?;
        let threshold = match land.biome {
            Biome::Forest | Biome::Birch => 83,
            Biome::Taiga => 72,
            Biome::Meadow => 11,
            Biome::Plains => 8,
            _ => 0,
        };
        if chance >= threshold
            || land.top + 11 < low
            || land.top + 1 >= end
            || !self.fertile(land, layer, x, z)
        {
            return None;
        }
        let species = match land.biome {
            Biome::Taiga => Tree::Spruce,
            Biome::Birch => Tree::Birch,
            _ if hash.is_multiple_of(6) => Tree::Birch,
            _ => Tree::Oak,
        };
        let height = match species {
            Tree::Spruce => 7 + (hash % 4) as i32,
            Tree::Birch => 5 + (hash % 3) as i32,
            Tree::Oak => 4 + (hash % 3) as i32,
        };
        Some(Crown {
            anchor,
            base: land.top + 1,
            height,
            species,
            biome: land.biome,
            layer_y: layer.map_or(i32::MIN, |l| l.datum),
        })
    }
}

struct Row {
    y: i32,
    occupied: u16,
    logs: u16,
    tokens: [u8; 16],
    biome: u16,
}

impl Row {
    fn token(&self, samples: i32) -> Option<u8> {
        let majority = self.occupied.count_ones() as i32 * 2 >= samples;
        let candidates = if majority {
            let leaves = self.occupied & !self.logs;
            if leaves.count_ones() >= self.logs.count_ones() {
                leaves
            } else {
                self.logs
            }
        } else {
            // Preserve a rooted trunk through its crown's finer LOD cells.
            self.logs
        };
        (candidates != 0).then(|| self.tokens[candidates.trailing_zeros() as usize])
    }
}

struct Footprint {
    x: i64,
    z: i64,
    width: i32,
}

impl Footprint {
    fn stamp<const NEAR_RUIN: bool>(
        &self,
        rows: &mut SmallVec<[Row; 12]>,
        crown: Crown,
        terrain: &Terrain,
        ruins: &[Ruin],
        range: Rows,
    ) {
        let head = crown.base + crown.height - 1;
        let min = crown.base.max(range.start).max(terrain.floor + 1);
        let max = (head + 2).min(range.end - 1).min(terrain.ceiling - 1);
        let base_biome = terrain.biomes.id(crown.biome);
        for y in min..=max {
            let dy = y - head;
            let radius = crown.radius(dy);
            let mut changed = None;
            for iz in 0..self.width {
                let z = self.z + i64::from(iz);
                let dz = (z - crown.anchor.z) as i32;
                if dz.abs() > radius.unwrap_or(0) {
                    continue;
                }
                for ix in 0..self.width {
                    let x = self.x + i64::from(ix);
                    let dx = (x - crown.anchor.x) as i32;
                    let trunk = dx == 0 && dz == 0 && y <= head;
                    let token = if trunk {
                        crown.species.trunk().token()
                    } else if let Some(r) = radius
                        && dx.abs() <= r
                        && crown.keeps_leaf(dx, dz, dy, r)
                    {
                        crown.species.leaf_token(dx.abs() + dz.abs() + dy.max(0))
                    } else {
                        continue;
                    };
                    // Native masonry follows trees in its layer. A trunk in
                    // a later layer can replace masonry; a leaf never can.
                    if NEAR_RUIN
                        && ruins
                            .iter()
                            .any(|r| (!trunk || r.layer_y >= crown.layer_y) && r.occupies(x, y, z))
                    {
                        continue;
                    }
                    let index = *changed.get_or_insert_with(|| {
                        if let Some(index) = rows.iter().position(|row| row.y == y) {
                            index
                        } else {
                            rows.push(Row {
                                y,
                                occupied: 0,
                                logs: 0,
                                tokens: [0; 16],
                                biome: base_biome,
                            });
                            rows.len() - 1
                        }
                    });
                    let row = &mut rows[index];
                    let pixel = (iz * self.width + ix) as usize;
                    let bit = 1 << pixel;
                    if trunk || row.occupied & bit == 0 {
                        row.occupied |= bit;
                        row.tokens[pixel] = token;
                        if trunk {
                            row.logs |= bit;
                        }
                    }
                }
            }
        }
    }
}

impl Terrain {
    fn crowns(&self, x: i32, z: i32, width: i32, side: usize, range: Rows) -> SmallVec<[Crown; 8]> {
        let mainland = (range.start - 180..range.end).contains(&self.zero);
        let mut crowns = SmallVec::new();
        // A crown is at most seven blocks across. Coarser tiles cannot
        // represent an individual tree without turning it into a broad slab.
        if (!mainland && self.layers.is_empty())
            || self.floor >= range.end - 1
            || self.ceiling <= range.start
            || !matches!(width, 1 | 2 | 4)
        {
            return crowns;
        }
        let min_x = i64::from(x);
        let min_z = i64::from(z);
        let max_x = min_x + i64::from(width) * side as i64 - 1;
        let max_z = min_z + i64::from(width) * side as i64 - 1;
        for layer in std::iter::once(None).chain(
            self.layers
                .iter()
                .copied()
                .filter(|l| range.intersects(l.datum))
                .map(Some),
        ) {
            if layer.is_none() && !mainland {
                continue;
            }
            let seed = layer.map_or(self.seed, |l| l.seed);
            for gz in Anchor::cells(min_z, max_z) {
                for gx in Anchor::cells(min_x, max_x) {
                    let anchor = Anchor::at(seed, gx, gz);
                    if !(min_x - CROWN_RADIUS..=max_x + CROWN_RADIUS).contains(&anchor.x)
                        || !(min_z - CROWN_RADIUS..=max_z + CROWN_RADIUS).contains(&anchor.z)
                    {
                        continue;
                    }
                    let spring = layer
                        .is_none()
                        .then(|| {
                            self.spring_near(
                                anchor.x.div_euclid(16) as i32,
                                anchor.z.div_euclid(16) as i32,
                            )
                        })
                        .flatten();
                    if let Some(crown) = self.crown(anchor, layer, spring, range.start, range.end) {
                        crowns.push(crown);
                    }
                }
            }
        }
        crowns
    }

    fn nearby_ruins(
        &self,
        x: i32,
        z: i32,
        width: i32,
        side: usize,
        crowns: &[Crown],
        range: Rows,
    ) -> SmallVec<[Ruin; 1]> {
        let mut ruins = SmallVec::new();
        if !self.structures || crowns.is_empty() {
            return ruins;
        }
        let (x, z) = (i64::from(x), i64::from(z));
        let size = i64::from(width) * side as i64;
        let mainland = (range.start - 180..range.end).contains(&self.zero);
        for layer in std::iter::once(None).filter(|_| mainland).chain(
            self.layers
                .iter()
                .copied()
                .filter(|l| range.intersects(l.datum))
                .map(Some),
        ) {
            let seed = layer.map_or(self.seed, |l| l.seed);
            for gz in (z - 3).div_euclid(72)..=(z + size + 2).div_euclid(72) {
                for gx in (x - 3).div_euclid(72)..=(x + size + 2).div_euclid(72) {
                    let Some(a) = ruin_anchor(seed, gx, gz) else {
                        continue;
                    };
                    if !(x - 3..x + size + 3).contains(&a.0)
                        || !(z - 3..z + size + 3).contains(&a.1)
                        || !crowns.iter().any(|c| {
                            (c.anchor.x - a.0).abs() <= CROWN_RADIUS + 3
                                && (c.anchor.z - a.1).abs() <= CROWN_RADIUS + 3
                        })
                    {
                        continue;
                    }
                    if let Some(ruin) = self.ruin_at(layer, a, range.start, range.end) {
                        ruins.push(ruin);
                    }
                }
            }
        }
        ruins
    }

    pub(super) fn preview<const VOLUME: bool>(&self, x: i32, z: i32, width: i32) -> Column {
        let mut column = self.geology::<VOLUME>(x, z, Rows::ALL);
        let crowns = self.crowns(x, z, width, 1, Rows::ALL);
        if !crowns.is_empty() {
            let ruins = self.nearby_ruins(x, z, width, 1, &crowns, Rows::ALL);
            self.paint_crowns(&mut column, x, z, width, crowns.iter(), &ruins, Rows::ALL);
        }
        column
    }

    pub(super) fn canopy_grid(&self, x: i32, z: i32, width: i32, side: usize) -> Vec<Column> {
        self.canopy_rows(x, z, width, side, Rows::ALL)
    }

    pub(super) fn canopy_rows(
        &self,
        x: i32,
        z: i32,
        width: i32,
        side: usize,
        range: Rows,
    ) -> Vec<Column> {
        // Grid callers normally request 16 by 16. Keep the temporary feature
        // list bounded even when another caller requests a larger grid.
        let Some(last) = side
            .checked_sub(1)
            .and_then(|n| i32::try_from(n).ok())
            .and_then(|n| n.checked_mul(width))
        else {
            return Vec::new();
        };
        if x.checked_add(last).is_none() || z.checked_add(last).is_none() {
            return Vec::new();
        }
        let batch = side <= 16;
        let crowns = if batch {
            self.crowns(x, z, width, side, range)
        } else {
            SmallVec::new()
        };
        let mut out = Vec::with_capacity(side * side);
        if batch && crowns.is_empty() {
            for iz in 0..side as i32 {
                for ix in 0..side as i32 {
                    out.push(self.geology::<true>(x + ix * width, z + iz * width, range));
                }
            }
            return out;
        }
        let ruins = self.nearby_ruins(x, z, width, side, &crowns, range);
        for iz in 0..side as i32 {
            let wz = z + iz * width;
            let low_z = i64::from(wz) - CROWN_RADIUS;
            let high_z = i64::from(wz) + i64::from(width) - 1 + CROWN_RADIUS;
            let row: SmallVec<[&Crown; 8]> = crowns
                .iter()
                .filter(|c| (low_z..=high_z).contains(&c.anchor.z))
                .collect();
            for ix in 0..side as i32 {
                let wx = x + ix * width;
                if !batch {
                    out.push(self.preview::<true>(wx, wz, width));
                    continue;
                }
                let mut column = self.geology::<true>(wx, wz, range);
                if !row.is_empty() {
                    let low_x = i64::from(wx) - CROWN_RADIUS;
                    let high_x = i64::from(wx) + i64::from(width) - 1 + CROWN_RADIUS;
                    self.paint_crowns(
                        &mut column,
                        wx,
                        wz,
                        width,
                        row.iter()
                            .copied()
                            .filter(|c| (low_x..=high_x).contains(&c.anchor.x)),
                        &ruins,
                        range,
                    );
                }
                out.push(column);
            }
        }
        out
    }

    fn paint_crowns<'a>(
        &self,
        column: &mut Column,
        x: i32,
        z: i32,
        width: i32,
        crowns: impl Iterator<Item = &'a Crown>,
        ruins: &[Ruin],
        range: Rows,
    ) {
        let footprint = Footprint {
            x: i64::from(x),
            z: i64::from(z),
            width,
        };
        let mut rows = SmallVec::<[Row; 12]>::new();
        if ruins.is_empty()
            || !ruins.iter().any(|r| {
                (footprint.x - 3..footprint.x + i64::from(width) + 3).contains(&r.x)
                    && (footprint.z - 3..footprint.z + i64::from(width) + 3).contains(&r.z)
            })
        {
            for crown in crowns {
                footprint.stamp::<false>(&mut rows, *crown, self, &[], range);
            }
        } else {
            for crown in crowns {
                footprint.stamp::<true>(&mut rows, *crown, self, ruins, range);
            }
        }
        rows.sort_unstable_by_key(|r| r.y);
        let mut visible = SmallVec::<[Span; 8]>::new();
        let mut shade = super::daylight::MainlandShade::default();
        for row in rows {
            let Some(token) = row.token(width * width) else {
                continue;
            };
            let y = row.y as i16;
            // A real crown can overhang a cliff. Its leaves never replace
            // liquid, an intersecting upper island, or a clipped bedrock cap.
            if column.spans.iter().any(|s| s.min <= y && y < s.max) {
                continue;
            }
            let state = BlockStateId(self.mat.state(token));
            visible.push(Span {
                min: y,
                max: y + 1,
                state,
                biome: row.biome,
                light: shade.limit(
                    self,
                    footprint.x,
                    footprint.z,
                    row.y,
                    self.far_sky.light(row.y),
                ),
            });
            if column.surface.is_none_or(|s| s.height <= row.y) {
                let water = column
                    .surface
                    .and_then(|s| s.water)
                    .filter(|p| p.0 > row.y + 1);
                column.surface = Some(Surface {
                    height: row.y + 1,
                    state,
                    biome: row.biome,
                    water,
                });
            }
        }
        if !visible.is_empty() {
            let old = std::mem::take(&mut column.spans);
            if old.windows(2).any(|pair| pair[0].max > pair[1].min) {
                // A low sky island can overlap a high continent. Keep the
                // later natural span at each height and merge the new air-only
                // tree runs into ascending order for footprint reduction.
                merge_crossed_layers(
                    column,
                    old,
                    visible,
                    BlockStateId(self.mat.id(Block::Water)),
                );
                return;
            }
            let mut trees = visible.into_iter().peekable();
            for span in old {
                while trees.peek().is_some_and(|t| t.max <= span.min) {
                    column.push(trees.next().unwrap());
                }
                column.push(span);
            }
            for span in trees {
                column.push(span);
            }
        }
    }
}

#[cold]
fn merge_crossed_layers(
    column: &mut Column,
    base: Spans,
    trees: SmallVec<[Span; 8]>,
    water: BlockStateId,
) {
    let mut cells = [None; super::HEIGHT];
    for span in base.into_iter().chain(trees) {
        cells[(i32::from(span.min) - MIN) as usize..(i32::from(span.max) - MIN) as usize]
            .fill(Some(span));
    }
    for (i, cell) in cells.into_iter().enumerate() {
        if let Some(span) = cell {
            let min = (MIN + i as i32) as i16;
            column.push(Span {
                min,
                max: min + 1,
                ..span
            });
        }
    }
    // The later layer may lie below an earlier mountain peak. Recover the
    // highest visible solid and any overlying water from the resolved spans.
    column.surface = column
        .spans
        .iter()
        .rev()
        .find(|s| s.state != water)
        .map(|s| Surface {
            height: i32::from(s.max),
            state: s.state,
            biome: s.biome,
            water: column
                .spans
                .last()
                .filter(|top| top.state == water)
                .map(|top| (i32::from(top.max), water)),
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_land_layers_keep_the_later_material_and_highest_surface() {
        let span = |min, max, state| Span {
            min,
            max,
            state: BlockStateId(state),
            biome: 1,
            light: 0xf0,
        };
        let base: Spans = [span(8, 20, 1), span(20, 23, 2), span(10, 12, 5)]
            .into_iter()
            .collect();
        let trees = [span(4, 6, 6)].into_iter().collect();
        let mut column = Column::default();
        merge_crossed_layers(&mut column, base, trees, BlockStateId(2));
        assert_eq!(
            column.spans.as_slice(),
            &[
                span(4, 6, 6),
                span(8, 10, 1),
                span(10, 12, 5),
                span(12, 20, 1),
                span(20, 23, 2)
            ]
        );
        let surface = column.surface.unwrap();
        assert_eq!(
            (surface.height, surface.state, surface.water),
            (20, BlockStateId(1), Some((23, BlockStateId(2))))
        );
    }
}
