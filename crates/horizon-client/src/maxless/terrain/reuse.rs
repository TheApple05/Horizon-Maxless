//! Immutable generator output below the save overlay. Frames share an exact
//! integer anchor. No writer, database handle, viewer grant or observed block
//! is reachable through this cache.
use super::*;
use crate::maxless::{Settings, Window};
use std::{
    collections::{BTreeMap, VecDeque},
    mem::size_of,
    sync::Mutex,
};

const SIDE: usize = 16;
const N: usize = SIDE * SIDE;
const SHARDS: usize = 16;
const BYTE_LIMIT: usize = 64 * 1024 * 1024 / SHARDS;
const ENTRY_LIMIT: usize = 32_768 / SHARDS;

#[derive(Clone, Copy)]
pub(super) struct Rows {
    pub start: i32,
    pub end: i32,
}

impl Rows {
    pub const ALL: Self = Self {
        start: MIN,
        end: MAX + 1,
    };
    pub fn intersects(self, datum: i32) -> bool {
        datum + ISLAND_REACH >= self.start && datum - ISLAND_REACH < self.end
    }
}

type Grid = (i32, i32, i32);
type Key = (Grid, i64);

/// Material runs are relative to the beginning of this interval. A present
/// band with no runs is known air. An absent band still needs sampling.
struct Band {
    height: i32,
    ends: Option<Box<[u32; N]>>,
    runs: Box<[Span]>,
}

impl Band {
    fn pack(columns: &[Column], rows: Rows) -> Option<Self> {
        if columns.len() != N {
            return None;
        }
        let count = columns.iter().map(|c| c.spans.len()).sum::<usize>();
        let mut runs = Vec::with_capacity(count);
        let mut ends = (count != 0).then(|| Box::new([0; N]));
        for (i, column) in columns.iter().enumerate() {
            let mut cursor = rows.start as i16;
            for &span in &column.spans {
                // Unresolved crossing layers require the original reducer.
                if span.min < cursor || span.min >= span.max || i32::from(span.max) > rows.end {
                    return None;
                }
                cursor = span.max;
                runs.push(Span {
                    min: span.min - rows.start as i16,
                    max: span.max - rows.start as i16,
                    ..span
                });
            }
            if let Some(ends) = &mut ends {
                ends[i] = runs.len() as u32;
            }
        }
        Some(Self {
            height: rows.end - rows.start,
            ends,
            runs: runs.into_boxed_slice(),
        })
    }

    fn bytes(&self) -> usize {
        // Include the FIFO key, tree, Arc and allocation overhead in the allowance.
        256 + self.runs.len() * size_of::<Span>()
            + usize::from(self.ends.is_some()) * size_of::<[u32; N]>()
    }

    fn append(&self, columns: &mut [Column], offset: i32, rows: Rows) {
        let Some(ends) = &self.ends else { return };
        let mut start = 0;
        for (col, &end) in columns.iter_mut().zip(ends.iter()) {
            for &span in &self.runs[start..end as usize] {
                let min = (offset + i32::from(span.min)).max(rows.start);
                let max = (offset + i32::from(span.max)).min(rows.end);
                if min < max {
                    col.push(Span {
                        min: min as i16,
                        max: max as i16,
                        ..span
                    });
                }
            }
            start = end as usize;
        }
    }
}

#[derive(Default)]
struct Shard {
    by_height: BTreeMap<Key, Arc<Band>>,
    fifo: VecDeque<Key>,
    bytes: usize,
}

impl Shard {
    fn admit(&mut self, key: Key, band: Arc<Band>) {
        let bytes = band.bytes();
        if self.by_height.contains_key(&key) || bytes > BYTE_LIMIT {
            return;
        }
        while self.bytes + bytes > BYTE_LIMIT || self.fifo.len() >= ENTRY_LIMIT {
            let oldest = self.fifo.pop_front().expect("nonempty grid allowance");
            self.bytes -= self.by_height.remove(&oldest).unwrap().bytes();
        }
        self.by_height.insert(key, band);
        self.fifo.push_back(key);
        self.bytes += bytes;
    }

    fn overlap(&self, grid: Grid, base: i64) -> Vec<(i32, Arc<Band>)> {
        let first = base + i64::from(MIN);
        let end = base + i64::from(MAX) + 1;
        self.by_height
            .range((grid, first - HEIGHT as i64 + 1)..(grid, end))
            .filter(|((_, start), band)| *start + i64::from(band.height) > first)
            .map(|((_, start), band)| ((*start - base) as i32, band.clone()))
            .collect()
    }
}

pub(crate) struct NaturalGrids {
    anchor: BigInt,
    world: [u8; 16],
    seed: u64,
    settings: Settings,
    mat: Materials,
    biomes: BiomeIds,
    shards: [Mutex<Shard>; SHARDS],
}

impl NaturalGrids {
    fn shard(&self, (x, z, stride): Grid) -> &Mutex<Shard> {
        let hash =
            mix(((x as u32 as u64) << 32 | z as u32 as u64) ^ (stride as u64).rotate_left(48));
        &self.shards[hash as usize % SHARDS]
    }
}

impl Terrain {
    pub fn connect_lod(
        &mut self,
        frame: &Window,
        previous: Option<&crate::maxless::storage::Store>,
    ) {
        self.connect_grids(frame, previous.and_then(|store| store.natural.as_ref()));
    }

    pub(crate) fn connect_grids(&mut self, frame: &Window, previous: Option<&Arc<NaturalGrids>>) {
        if let Some(grids) = previous
            && grids.world == frame.world_id
            && grids.settings == frame.settings
            && grids.seed == self.seed
            && grids.mat == self.mat
            && grids.biomes == self.biomes
            && let Ok(base) = i32::try_from(&self.frame_origin - &grids.anchor)
            && base % 16 == 0
        {
            self.grid_base = i64::from(base);
            self.natural = Some(grids.clone());
            return;
        }
        self.grid_base = 0;
        self.natural = Some(Arc::new(NaturalGrids {
            anchor: self.frame_origin.clone(),
            world: frame.world_id,
            seed: self.seed,
            settings: frame.settings.clone(),
            mat: self.mat.clone(),
            biomes: self.biomes.clone(),
            shards: Default::default(),
        }));
    }

    pub(super) fn natural_grid(&self, x: i32, z: i32, width: i32, side: usize) -> Vec<Column> {
        if let Some(cache) = &self.natural
            && side == SIDE
            && width > 0
            && (width as u32).is_power_of_two()
            && (x | z) & 15 == 0
            && let Some(last) = width.checked_mul(SIDE as i32 - 1)
            && x.checked_add(last).is_some()
            && z.checked_add(last).is_some()
        {
            let (columns, shared) = self.assemble_grid(cache, (x, z, width));
            if shared > 0 {
                REUSED.fetch_add((shared / 16) as u64, Ordering::Relaxed);
            }
            GENERATED.fetch_add((HEIGHT as u64 - shared as u64) / 16, Ordering::Relaxed);
            return columns;
        }
        self.canopy_grid(x, z, width, side)
    }

    /// Get references under the lock, then do all generation and conversion
    /// outside it. A concurrent eviction cannot invalidate these references.
    fn assemble_grid(&self, cache: &NaturalGrids, key: Grid) -> (Vec<Column>, i32) {
        let (x, z, width) = key;
        let shard = cache.shard(key);
        let hits = shard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .overlap(key, self.grid_base);
        let admit = |rows: Rows, band| {
            shard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .admit((key, self.grid_base + i64::from(rows.start)), band);
        };
        if hits.is_empty() {
            let columns = self.canopy_grid(x, z, width, SIDE);
            if let Some(band) = Band::pack(&columns, Rows::ALL) {
                admit(Rows::ALL, Arc::new(band));
            }
            return (columns, 0);
        }
        let mut out = vec![Column::default(); N];
        let mut shared = 0;
        let mut cursor = MIN;
        for (offset, band) in hits {
            if cursor >= MAX + 1 {
                break;
            }
            if cursor < offset {
                let rows = Rows {
                    start: cursor,
                    end: offset,
                };
                let partial = self.canopy_rows(x, z, width, SIDE, rows);
                let Some(fresh) = Band::pack(&partial, rows) else {
                    return (self.canopy_grid(x, z, width, SIDE), 0);
                };
                fresh.append(&mut out, cursor, rows);
                admit(rows, Arc::new(fresh));
                cursor = offset;
            }
            let end = (offset + band.height).min(MAX + 1);
            if cursor < end {
                band.append(&mut out, offset, Rows { start: cursor, end });
                shared += end - cursor;
                cursor = end;
            }
        }
        if cursor <= MAX {
            let rows = Rows {
                start: cursor,
                end: MAX + 1,
            };
            let partial = self.canopy_rows(x, z, width, SIDE, rows);
            let Some(fresh) = Band::pack(&partial, rows) else {
                return (self.canopy_grid(x, z, width, SIDE), 0);
            };
            fresh.append(&mut out, cursor, rows);
            admit(rows, Arc::new(fresh));
        }
        let water = BlockStateId(self.mat.id(Block::Water));
        for col in &mut out {
            col.surface = col
                .spans
                .iter()
                .rev()
                .find(|s| s.state != water)
                .map(|s| Surface {
                    height: i32::from(s.max),
                    state: s.state,
                    biome: s.biome,
                    water: col
                        .spans
                        .last()
                        .filter(|top| top.state == water)
                        .map(|top| (i32::from(top.max), water)),
                });
        }
        (out, shared)
    }
}

use std::sync::atomic::{AtomicU64, Ordering};
static REUSED: AtomicU64 = AtomicU64::new(0);
static GENERATED: AtomicU64 = AtomicU64::new(0);

/// Process totals, in 16-block-high grid intervals. Integrated seats share
/// a process. These count natural terrain only, before the saved overlay.
pub fn natural_sections() -> (u64, u64) {
    (
        REUSED.load(Ordering::Relaxed),
        GENERATED.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(origin: BigInt, spacing: u32) -> Window {
        Window {
            world_id: [7; 16],
            spawn_origin: BigInt::ZERO,
            origin,
            settings: Settings {
                spacing,
                ..Settings::default()
            },
        }
    }

    fn terrain(w: &Window, old: Option<&Terrain>) -> Terrain {
        let mut t = Terrain::test_lod(671233, &w.origin, &w.settings);
        t.connect_grids(w, old.and_then(|t| t.natural.as_ref()));
        t
    }

    fn check(t: &Terrain, grid: Grid) -> i32 {
        let (x, z, width) = grid;
        let (actual, shared) = t.assemble_grid(t.natural.as_ref().unwrap(), grid);
        let reference = t.canopy_grid(x, z, width, SIDE);
        assert_eq!(actual.len(), reference.len());
        for (i, (a, b)) in actual.iter().zip(reference.iter()).enumerate() {
            assert_eq!(a, b, "grid={grid:?} cell={i} base={}", t.grid_base);
        }
        shared / 16
    }

    #[test]
    fn climb_retains_32_sections_and_reversal_restores_all_40() {
        let initial = terrain(&frame(0.into(), 512), None);
        let up = terrain(&frame(128.into(), 512), Some(&initial));
        let down = terrain(&frame(0.into(), 512), Some(&up));
        let grid = (-64, 0, 4);
        assert_eq!(check(&initial, grid), 0);
        assert_eq!(check(&up, grid), 32);
        assert_eq!(check(&down, grid), 40);
        assert_eq!(check(&up, (0, 0, 4)), 0);
        assert_eq!(check(&up, (-64, 0, 8)), 0);
        let deep = terrain(&frame((-16).into(), 512), Some(&down));
        assert_eq!(check(&deep, grid), 39);
    }

    #[test]
    fn disjoint_cuts_match_fresh_caves_crowns_water_and_bedrock() {
        let huge = BigInt::from(1) << 160usize;
        for (base, spacing, bounds) in [
            (BigInt::ZERO, 128, true),
            (BigInt::from(-256), 512, false),
            (BigInt::from(288), 301, false),
            (huge.clone(), 256, false),
            (-huge, 4096, false),
        ] {
            let mut previous = None;
            for offset in [0, 640, 128, -128, 16, 80, 0] {
                let mut w = frame(&base + offset, spacing);
                if bounds {
                    w.settings.floor = Some((-150).into());
                    w.settings.ceiling = Some(376.into());
                }
                let t = terrain(&w, previous.as_ref());
                for grid in [
                    (-128, -128, 16),
                    (0, 0, 4),
                    (-16, 32, 1),
                    (32, 64, 2),
                    (512, -384, 8),
                ] {
                    check(&t, grid);
                }
                previous = Some(t);
            }
        }
    }

    #[test]
    fn grid_identity_changes_on_world_recipe_palette_or_wide_jump() {
        let first = frame(0.into(), 512);
        let t = terrain(&first, None);
        let hits = |later: &Terrain| {
            Arc::ptr_eq(t.natural.as_ref().unwrap(), later.natural.as_ref().unwrap())
        };
        assert!(hits(&terrain(&frame((-640).into(), 512), Some(&t))));
        let mut other = first.clone();
        other.world_id[0] ^= 1;
        assert!(!hits(&terrain(&other, Some(&t))));
        assert!(!hits(&terrain(&frame(0.into(), 128), Some(&t))));
        assert!(!hits(&terrain(
            &frame(BigInt::from(1) << 100usize, 512),
            Some(&t)
        )));
        let mut new_seed = Terrain::test_lod(1, &first.origin, &first.settings);
        new_seed.connect_grids(&first, t.natural.as_ref());
        assert!(!hits(&new_seed));
    }

    #[test]
    fn partial_spans_clip_and_merge_without_filling_air() {
        let mut input = vec![Column::default(); N];
        let pillar = Span {
            min: -77,
            max: 71,
            state: BlockStateId(4),
            biome: 2,
            light: 0xf0,
        };
        let film = Span {
            min: 72,
            max: 73,
            state: BlockStateId(6),
            ..pillar
        };
        input[0].push(pillar);
        input[0].push(film);
        let band = Band::pack(&input, Rows::ALL).unwrap();
        let mut out = vec![Column::default(); N];
        for rows in [Rows { start: -64, end: 0 }, Rows { start: 0, end: 128 }] {
            band.append(&mut out, MIN, rows);
        }
        assert_eq!(&*out[0].spans, &[Span { min: -64, ..pillar }, film]);
        assert!(out[1..].iter().all(|c| c.spans.is_empty()));
        input[0].spans.push(pillar);
        assert!(Band::pack(&input, Rows::ALL).is_none());
        assert!(Band::pack(&input[..255], Rows::ALL).is_none());
    }

    #[test]
    fn empty_and_dense_records_share_a_strict_retention_budget() {
        let mut shard = Shard::default();
        let air = Arc::new(Band::pack(&vec![Column::default(); N], Rows::ALL).unwrap());
        for i in 0..ENTRY_LIMIT * 2 {
            shard.admit(((0, 0, 4), i as i64 * HEIGHT as i64), air.clone());
        }
        assert_eq!(shard.fifo.len(), ENTRY_LIMIT);
        assert!(shard.overlap((0, 0, 4), 0).is_empty());
        let span = Span {
            min: 0,
            max: 1,
            state: BlockStateId(2),
            biome: 0,
            light: 0,
        };
        let dense = Arc::new(Band {
            height: 640,
            ends: None,
            runs: vec![span; N * 80].into_boxed_slice(),
        });
        for i in 0..100 {
            shard.admit(((0, 0, 16), i), dense.clone());
            assert!(shard.bytes <= BYTE_LIMIT);
        }
        assert_eq!(shard.by_height.len(), shard.fifo.len());
    }
}
