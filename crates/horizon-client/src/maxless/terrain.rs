//! Native terrain for Maxless windows. Every field, feature and palette cell
//! has a world-space address. Shifting the local window changes only the
//! resident slice of the world.
mod canopy;
mod caves;
mod daylight;
pub use daylight::CeilingSky;
pub(crate) use daylight::FarSky;
pub(super) use daylight::sky_grid;
mod features;
mod handoff;
pub use handoff::Handoff;
mod land;
mod landmarks;
pub use landmarks::{lava_spring, nearest_stronghold, stronghold_eye};
mod materials;
mod noise;
mod reuse;
pub(crate) use reuse::NaturalGrids;
use reuse::Rows;
pub use reuse::natural_sections;
#[cfg(test)]
mod tests;

use super::{SHAPE, SLAB_HEIGHT, SLABS, compact::low16};
use crate::{
    chunk::{BIOME_STRATEGY, Chunk, ColumnLayout, Section},
    lod::{Column, Span, Spans, Surface},
    streaming::{ChunkGenerator, LodSampler, Proto},
};
use caves::Caves;
use horizon_core::paletted::PalettedContainer;
use horizon_world::registry::{BlockRegistry, BlockStateId};
use land::{Land, SEA, SkyLayer, mainland};
use materials::{Biome, BiomeIds, Block, Materials};
use noise::{altitude_rows, at, local, mix, split};
use num_bigint::{BigInt, Sign};
use std::sync::{Arc, OnceLock};

const MIN: i32 = SHAPE.min_y;
const MAX: i32 = MIN + SHAPE.height - 1;

const SECTION_GRID: i32 = MIN - 16;
const GEODE_GRID: i32 = MIN - 64;
const MAINLAND_REACH: i32 = 200;
pub(super) const FIRST_ISLAND: i32 = 230;
const CAVE_GROWTH: i32 = 6;
// Includes the keel below an island and the trees and biome halo above it.
const ISLAND_REACH: i32 = 130;
const HEIGHT: usize = (MAX - MIN + 1) as usize;

fn mainland_mouth_region(seed: u64, x: i64, z: i64) -> bool {
    x.unsigned_abs().max(z.unsigned_abs()) > 24 && noise::noise(seed ^ 877, x, z, 91) > 0.21
}

fn terrain_seed(seed: i64) -> u64 {
    mix(seed as u64 ^ 0x6d61_786c_6573_7301)
}

// The mainland only needs ordering beyond the relief and feature halo.
// Inspect the origin directly instead of subtracting a wide value from zero.
fn mainland_zero(origin: &BigInt) -> i32 {
    i32::try_from(origin)
        .map(|y| -y.clamp(-1_000_000, 1_000_000))
        .unwrap_or_else(|_| {
            if origin.sign() == Sign::Minus {
                1_000_000
            } else {
                -1_000_000
            }
        })
}

fn sky_phase(origin: &BigInt, spacing: i32) -> i32 {
    if spacing.count_ones() == 1 {
        i32::from(low16(origin)) & (spacing - 1)
    } else {
        i32::try_from(origin % spacing).expect("remainder fits its divisor")
    }
}

fn sky_layers(seed: u64, origin: &BigInt, zero: i32, spacing: i32) -> Vec<SkyLayer> {
    let drift = (spacing / 16).min(24);
    let reach = ISLAND_REACH + drift;
    // Only nominal belts in this interval can displace geometry into view.
    // The first actual belt is at absolute FIRST_ISLAND.
    let low = (MIN - reach).max(zero + FIRST_ISLAND);
    let high = MAX + reach;
    if low > high {
        return Vec::new();
    }
    let phase = sky_phase(origin, spacing);
    let mut nominal = low + (FIRST_ISLAND - low - phase).rem_euclid(spacing);
    if nominal > high {
        // In a sky gap even a very large origin needs no belt address or hash.
        return Vec::new();
    }
    let (index, _) = split(&(origin + nominal - FIRST_ISLAND), spacing);
    let rows = ((high - nominal) / spacing + 1) as usize;
    let mut layers = Vec::new();
    for (i, layer_seed) in altitude_rows(seed ^ 857, &index, rows)
        .into_iter()
        .enumerate()
    {
        let datum = nominal + ((layer_seed >> 17) % (2 * drift + 1) as u64) as i32 - drift;
        if datum + ISLAND_REACH >= MIN && datum - ISLAND_REACH <= MAX {
            layers.push(SkyLayer {
                seed: layer_seed,
                datum,
                spacing,
                first: i == 0 && index == BigInt::ZERO,
            });
        }
        nominal += spacing;
    }
    layers
}

pub struct Terrain {
    seed: u64,
    frame_origin: BigInt,
    // Never includes a saved column or a viewer's visibility mask.
    pub(crate) natural: Option<Arc<NaturalGrids>>,
    grid_base: i64,
    handoff: Option<handoff::Overlap>,
    /// Local height of absolute Y=0, saturated outside the generation halo.
    zero: i32,
    floor: i32,
    ceiling: i32,
    structures: bool,
    spring: OnceLock<[i32; 3]>,
    layers: Vec<SkyLayer>,
    // Far samplers need neither decorated blocks nor caves above the mainland.
    // Daylight probes and detailed generation can still request either field.
    caves: OnceLock<Box<Caves>>,
    mouths: OnceLock<Box<Caves>>,
    deposits: OnceLock<Deposits>,
    mat: Materials,
    biomes: BiomeIds,
    daylight: daylight::Daylight,
    pub(super) far_sky: FarSky,
    // Only used by far surfaces. The first sky also illuminates the
    // mainland when the islands themselves are above the render window.
    first_sky: Option<SkyLayer>,
}

struct Deposits {
    // Includes one section below and above the window for cross-face veins.
    section_seeds: Vec<u64>,
    geode_seeds: Vec<u64>,
    geode_min: i32,
}

impl Deposits {
    fn new(seed: u64, origin: &BigInt) -> Self {
        let (section, _) = split(&(origin + SECTION_GRID), 16);
        let section_seeds = altitude_rows(seed ^ 1543, &section, HEIGHT / 16 + 2);
        // The local origin can be any multiple of 16. Align the first
        // candidate cell and its seed to the same absolute 64-block grid.
        let (geode_grid, phase) = split(&(origin + GEODE_GRID), 64);
        let geode_min = GEODE_GRID - phase;
        let geode_seeds = altitude_rows(
            seed ^ 1619,
            &geode_grid,
            HEIGHT / 64 + 2 + usize::from(phase != 0),
        );
        Self {
            section_seeds,
            geode_seeds,
            geode_min,
        }
    }
}

struct Buffer {
    x: i64,
    z: i64,
    layout: ColumnLayout,
    // Resolve generation-local material tokens to registry states when packing.
    blocks: Vec<u8>,
    biomes: Vec<u32>,
    // Whole attached formations, including their support outside this frame.
    // A geode intersecting one must remove the entire attached chain.
    growth: Vec<Growth>,
}

#[derive(Clone, Copy)]
struct CaveLane<'a> {
    deposits: &'a Deposits,
    lane: usize,
    x: i64,
    z: i64,
    patch: f32,
}

impl CaveLane<'_> {
    fn anchor(&self, y: i32) -> u64 {
        let seed = self.deposits.section_seeds[(y - SECTION_GRID) as usize / 16];
        at(seed ^ y.rem_euclid(16) as u64, self.x, self.z)
    }

    /// A few broad stalagmites and curtains amid the individual tips. Each
    /// formation narrows toward a jittered point in its own 15-block cell.
    fn dripstone_height(&self, y: i32, ceiling: bool) -> i32 {
        let Self { x, z, deposits, .. } = *self;
        let seed = deposits.geode_seeds[(y - deposits.geode_min) as usize / 64]
            ^ if ceiling { 0x38a5 } else { 0x7d1b };
        let h = at(seed, x.div_euclid(15), z.div_euclid(15));
        let dx = x.rem_euclid(15) - (4 + (h % 7) as i64);
        let dz = z.rem_euclid(15) - (4 + ((h >> 8) % 7) as i64);
        let d2 = dx * dx + dz * dz;
        let width = 5 + ((h >> 17) % 10) as i64;
        ((CAVE_GROWTH as i64 * (width - d2).max(0)) / width) as i32
    }
}

struct Growth {
    lane: usize,
    anchor: i32,
    tip: i32,
}

impl Buffer {
    fn new(cx: i32, cz: i32, plains: u16, layout: ColumnLayout) -> Self {
        let height = layout.sections() * 16;
        Self {
            x: i64::from(cx) * 16,
            z: i64::from(cz) * 16,
            layout,
            blocks: vec![0; height * 256],
            growth: Vec::new(),
            biomes: vec![u32::from(plains); height / 4 * 16],
        }
    }

    #[inline]
    fn near(&self, x: i64, z: i64, halo: i64) -> bool {
        (self.x - halo..=self.x + 15 + halo).contains(&x)
            && (self.z - halo..=self.z + 15 + halo).contains(&z)
    }

    fn index(&self, x: i64, y: i32, z: i64) -> Option<usize> {
        (self.near(x, z, 0) && (self.layout.min_y()..self.layout.max_y()).contains(&y)).then(|| {
            (y - self.layout.min_y()) as usize * 256
                + (z - self.z) as usize * 16
                + (x - self.x) as usize
        })
    }

    fn clear_growth_for_geode(&mut self, x: i64, y: i32, z: i64, radius: i32) {
        self.growth.retain(|g| {
            let dx = self.x + (g.lane % 16) as i64 - x;
            let dz = self.z + (g.lane / 16) as i64 - z;
            let low = g.tip.min(g.anchor);
            let high = g.tip.max(g.anchor);
            let dy = i64::from(y - y.clamp(low, high));
            if dx * dx + dy * dy + dz * dz > i64::from(radius).pow(2) {
                return true;
            }
            for at in low.max(self.layout.min_y())..=high.min(self.layout.max_y() - 1) {
                if at != g.anchor {
                    self.blocks[(at - self.layout.min_y()) as usize * 256 + g.lane] = 0;
                }
            }
            false
        });
    }

    fn into_chunk(self, cx: i32, cz: i32, mat: &Materials) -> Chunk {
        let mut sections = self
            .blocks
            .as_chunks::<4096>()
            .0
            .iter()
            .zip(self.biomes.as_chunks::<64>().0)
            .map(|(blocks, biomes)| {
                let biomes = if biomes.iter().all(|&v| v == biomes[0]) {
                    PalettedContainer::new(BIOME_STRATEGY, biomes[0])
                } else {
                    PalettedContainer::from_values(BIOME_STRATEGY, biomes)
                };
                Section {
                    blocks: mat.pack_blocks(blocks),
                    biomes,
                    ..Section::default()
                }
            })
            .collect();
        Chunk::from_sections(cx, cz, self.layout, &mut sections)
    }
}

impl Terrain {
    /// Far slices are render-only. They have no handoff or daylight
    /// receiver, so don't construct the next set of sky-probe windows.
    pub(super) fn for_lod(
        seed: i64,
        origin: &BigInt,
        registry: &'static BlockRegistry,
        biomes: &crate::biome::Biomes,
        settings: &super::Settings,
    ) -> crate::Result<Self> {
        settings.validate()?;
        Ok(Self::geometry(
            seed,
            origin,
            settings,
            Materials::for_lod(registry)?,
            BiomeIds::load(biomes),
        ))
    }

    #[cfg(test)]
    pub(super) fn test_lod(seed: i64, origin: &BigInt, settings: &super::Settings) -> Self {
        Self::geometry(
            seed,
            origin,
            settings,
            Materials::for_test(),
            BiomeIds::for_test(),
        )
    }

    pub fn new(
        seed: i64,
        origin: BigInt,
        registry: &BlockRegistry,
        biomes: &crate::biome::Biomes,
        settings: &super::Settings,
    ) -> crate::Result<Self> {
        if !(128..=4096).contains(&settings.spacing) {
            return Err("Maxless island spacing must be between 128 and 4096 blocks".into());
        }
        Ok(Self::with_materials(
            seed,
            &origin,
            settings,
            Materials::load(registry)?,
            BiomeIds::load(biomes),
        ))
    }

    fn with_materials(
        seed: i64,
        origin: &BigInt,
        settings: &super::Settings,
        mat: Materials,
        biomes: BiomeIds,
    ) -> Self {
        let mut terrain = Self::geometry(seed, origin, settings, mat, biomes);
        terrain.daylight = daylight::Daylight::new(seed, origin, settings, &terrain);
        terrain
    }

    fn geometry(
        seed: i64,
        origin: &BigInt,
        settings: &super::Settings,
        mat: Materials,
        biomes: BiomeIds,
    ) -> Self {
        debug_assert_eq!(low16(origin) & 15, 0, "Maxless origins align to sections");
        let seed = terrain_seed(seed);
        let zero = mainland_zero(origin);
        let floor = settings
            .floor
            .as_ref()
            .map_or(-2_000_000, |y| local(y, origin));
        let ceiling = settings
            .ceiling
            .as_ref()
            .map_or(2_000_000, |y| local(y, origin));
        let spacing = settings.spacing as i32;
        let layers = if floor > MAX || ceiling < MIN {
            Vec::new()
        } else {
            sky_layers(seed, origin, zero, spacing)
        };
        let first_sky = if zero + MAINLAND_REACH + 32 < MIN
            || zero + daylight::LOWEST_SUN > MAX
            || ceiling <= zero + FIRST_ISLAND + spacing / 2
        {
            None
        } else {
            layers.first().copied().filter(|l| l.first).or_else(|| {
                let mut layer = sky_layers(seed, &BigInt::ZERO, 0, spacing)
                    .into_iter()
                    .next()?;
                layer.datum += zero;
                Some(layer)
            })
        };
        Self {
            seed,
            frame_origin: origin.clone(),
            natural: None,
            grid_base: 0,
            handoff: None,
            zero,
            floor,
            ceiling,
            structures: settings.structures,
            spring: OnceLock::new(),
            layers,
            first_sky,
            caves: OnceLock::new(),
            mouths: OnceLock::new(),
            deposits: OnceLock::new(),
            mat,
            biomes,
            daylight: daylight::Daylight::default(),
            far_sky: FarSky::new(origin, zero, settings.spacing as i32, ceiling),
        }
    }

    fn caves(&self) -> &Caves {
        self.caves
            .get_or_init(|| Box::new(Caves::new(self.seed, &self.frame_origin)))
    }

    fn deposits(&self) -> &Deposits {
        self.deposits
            .get_or_init(|| Deposits::new(self.seed, &self.frame_origin))
    }

    /// Local top block of the continental surface. A new world starts at
    /// origin zero on the protected meadow, with the player's feet at top+1.
    pub fn surface(&self, x: i32, z: i32) -> i32 {
        mainland(self.seed, self.zero, i64::from(x), i64::from(z)).top
    }

    fn land_at(&self, layer: Option<SkyLayer>, x: i64, z: i64) -> Option<Land> {
        match layer {
            Some(layer) => layer.land(x, z),
            None => Some(mainland(self.seed, self.zero, x, z)),
        }
    }

    fn entrances(&self, ground: Land, x: i64, z: i64) -> bool {
        ground.top - self.zero > SEA + 5 && mainland_mouth_region(self.seed, x, z)
    }

    fn plant(&self, seed: u64, x: i64, z: i64, biome: Biome) -> Block {
        let h = at(seed ^ 7583, x, z);
        let frequency = match biome {
            Biome::Meadow => 28,
            Biome::Plains => 21,
            Biome::Birch | Biome::Forest => 17,
            Biome::Taiga => 12,
            _ => 0,
        };
        if h % 100 >= frequency {
            return Block::Air;
        }
        if biome == Biome::Taiga {
            return Block::Fern;
        }
        if !(h >> 12).is_multiple_of(if biome == Biome::Meadow { 4 } else { 13 }) {
            return Block::ShortGrass;
        }
        match at(seed ^ 7817, x.div_euclid(8), z.div_euclid(8)) % 4 {
            0 => Block::Poppy,
            1 => Block::OxeyeDaisy,
            2 => Block::Dandelion,
            _ => Block::Cornflower,
        }
    }

    pub fn column(&self, cx: i32, cz: i32) -> Chunk {
        let mut chunk = self.base_column(cx, cz);
        self.attach_sky(&mut chunk);
        chunk
    }

    pub(super) fn base_column(&self, cx: i32, cz: i32) -> Chunk {
        self.generate_band::<false>(cx, cz, SHAPE.column())
    }

    /// Fills only procedural geometry in a freshly assembled, unlit window.
    /// Each entry corresponds to one section, lowest first. Saved sections
    /// and all decoded simulation data remain owned by the caller. Install the
    /// destination sky boundary after assembling the column.
    pub(super) fn fill_missing_slabs(&self, chunk: &mut Chunk, missing: [bool; SLABS]) {
        let missing = self
            .handoff
            .as_ref()
            .map_or(missing, |previous| previous.fill(chunk, missing));
        let Some(first) = missing.iter().position(|&m| m) else {
            return;
        };
        // A hole in the middle of a saved column costs less as one full
        // generation than repeating both edge bands' horizontal sampling.
        let last = missing.iter().rposition(|&m| m).expect("missing slab") + 1;
        let generated = if first == 0 && last == SLABS {
            self.base_column(chunk.x, chunk.z)
        } else {
            let layout = ColumnLayout::new(
                MIN + SLAB_HEIGHT * first as i32,
                SLAB_HEIGHT * (last - first) as i32,
            )
            .expect("aligned Maxless slab");
            self.generate_band::<true>(chunk.x, chunk.z, layout)
        };
        if missing == [true; SLABS] {
            chunk.sections = generated.sections;
            return;
        }
        for (i, new) in generated.sections.into_iter().enumerate() {
            let slot = first + i;
            if missing[slot] {
                chunk.sections[slot] = new;
            }
        }
    }

    fn generate_band<const PARTIAL: bool>(&self, cx: i32, cz: i32, layout: ColumnLayout) -> Chunk {
        let (low, high) = if PARTIAL {
            (layout.min_y(), layout.max_y() - 1)
        } else {
            (MIN, MAX)
        };
        let plains = u32::from(self.biomes.id(Biome::Plains));
        if high < self.floor || low > self.ceiling {
            return Self::air_column(
                cx,
                cz,
                layout,
                PalettedContainer::new(BIOME_STRATEGY, plains),
            );
        }
        let layers = if PARTIAL {
            let first = self
                .layers
                .partition_point(|l| l.datum + ISLAND_REACH < low);
            let last = self
                .layers
                .partition_point(|l| l.datum - ISLAND_REACH <= high);
            &self.layers[first..last]
        } else {
            self.layers.as_slice()
        };
        // The continental climate extends through empty sky. Only its sixteen
        // biome sample columns can affect a frame above all mainland blocks.
        let above_mainland = self.zero + MAINLAND_REACH < low;
        if above_mainland && layers.is_empty() && self.floor < low && self.ceiling > high {
            // Every section contains exactly the same air and climate. Share
            // that section until a later block or light edit takes a copy.
            let plane = self.sky_biomes(cx, cz);
            let cells: [u32; 64] = std::array::from_fn(|i| plane[i % 16]);
            return Self::air_column(
                cx,
                cz,
                layout,
                PalettedContainer::from_values(BIOME_STRATEGY, &cells),
            );
        }
        let mut buf = Buffer::new(cx, cz, self.biomes.id(Biome::Plains), layout);
        if above_mainland {
            let plane = self.sky_biomes(cx, cz);
            for cells in buf.biomes.as_chunks_mut::<16>().0 {
                cells.copy_from_slice(&plane);
            }
        }
        // Below the entire surface halo, only the sixteen quart-center climates
        // are observable. Every other lane in that quart is deep rock or cave.
        let deep_land: Option<[Land; 16]> =
            (self.zero > high + 16).then(|| std::array::from_fn(|i| self.quart_land(cx, cz, i)));
        let mut has_rock = false;
        for iz in 0..16 {
            let mut cave_row = None;
            for ix in 0..16 {
                let (x, z) = (buf.x + ix as i64, buf.z + iz as i64);
                let lane = iz * 16 + ix;
                if !above_mainland {
                    let ground = deep_land.as_ref().map_or_else(
                        || mainland(self.seed, self.zero, x, z),
                        |lands| lands[iz / 4 * 4 + ix / 4],
                    );
                    // A neighboring geode may brush this band above a
                    // slope. Keep the full frame's mainland eligibility.
                    has_rock |= ground.top >= MIN;
                    let line = if ground.top >= low - 1 {
                        Some(
                            &cave_row.get_or_insert_with(|| self.caves().row(buf.x, z, low, high))
                                [ix],
                        )
                    } else {
                        None
                    };
                    if deep_land.is_some() {
                        self.ground_lane::<true, PARTIAL>(&mut buf, lane, x, z, ground, line);
                    } else {
                        self.ground_lane::<false, PARTIAL>(&mut buf, lane, x, z, ground, line);
                    }
                }
                for layer in layers {
                    if let Some(land) = layer.land(x, z) {
                        has_rock |= land.top >= low && land.bottom <= high;
                        self.island_lane(&mut buf, lane, x, z, land, layer.seed);
                    }
                }
            }
        }
        if has_rock {
            self.ores(&mut buf, cx, cz, low, high);
            self.geodes(&mut buf, low, high);
        }
        if (low - 180..=high).contains(&self.zero) {
            let spring = self.spring_near(cx, cz);
            self.features(&mut buf, None, spring);
            if let Some(at) = spring.filter(|[x, _, z]| (x >> 4, z >> 4) == (cx, cz)) {
                self.carve_spring(&mut buf, at);
            }
            if self.structures {
                self.portal_room(&mut buf, cx, cz);
            }
        }
        for layer in layers {
            self.features(&mut buf, Some(*layer), None);
        }
        // A quart touching either inclusive cap keeps the procedural biome.
        // Entirely excluded quarts agree with a wholly empty window after a shift.
        if self.floor > low {
            let rows = (self.floor - low) as usize;
            buf.blocks[..rows * 256].fill(0);
            buf.biomes[..rows / 4 * 16].fill(plains);
        }
        if self.ceiling < high {
            let rows = (self.ceiling - low + 1) as usize;
            buf.blocks[rows * 256..].fill(0);
            buf.biomes[rows.div_ceil(4) * 16..].fill(plains);
        }
        for cap in [self.floor, self.ceiling] {
            if (low..=high).contains(&cap) {
                let row = (cap - low) as usize * 256;
                buf.blocks[row..row + 256].fill(Block::Bedrock.token());
            }
        }
        buf.into_chunk(cx, cz, &self.mat)
    }

    fn air_column(cx: i32, cz: i32, layout: ColumnLayout, biomes: PalettedContainer) -> Chunk {
        let mut shared = [Arc::new(Section {
            biomes,
            ..Section::default()
        })];
        crate::chunk::share_uniform(&mut shared);
        let mut chunk = Chunk::with_layout(cx, cz, layout);
        let [section] = shared;
        chunk.sections.fill(section);
        chunk
    }

    fn quart_land(&self, cx: i32, cz: i32, i: usize) -> Land {
        let x = i64::from(cx) * 16 + (i % 4 * 4 + 2) as i64;
        let z = i64::from(cz) * 16 + (i / 4 * 4 + 2) as i64;
        mainland(self.seed, self.zero, x, z)
    }

    fn sky_biomes(&self, cx: i32, cz: i32) -> [u32; 16] {
        std::array::from_fn(|i| u32::from(self.biomes.id(self.quart_land(cx, cz, i).biome)))
    }

    fn ground_lane<const DEEP: bool, const PARTIAL: bool>(
        &self,
        buf: &mut Buffer,
        lane: usize,
        x: i64,
        z: i64,
        land: Land,
        line: Option<&caves::CaveLine>,
    ) {
        let (low, high) = if PARTIAL {
            (buf.layout.min_y(), buf.layout.max_y() - 1)
        } else {
            (MIN, MAX)
        };
        let biome_lane = (lane % 16) % 4 == 2 && (lane / 16) % 4 == 2;
        let quart = (lane / 64) * 4 + (lane % 16) / 4;
        let entrance = !DEEP && self.entrances(land, x, z);
        let deep = if DEEP {
            MAX + 1
        } else {
            self.zero + (8.0 * noise::noise(self.seed ^ 907, x, z, 47)) as i32
        };
        let deep_end = if DEEP {
            caves::HEIGHT
        } else {
            (land.top - 12 - caves::FIRST).clamp(0, caves::HEIGHT as i32) as usize
        };
        let start = if PARTIAL {
            (low - 2 * CAVE_GROWTH - 2 - caves::FIRST) as usize
        } else {
            0
        };
        let deep_end = if PARTIAL {
            deep_end.min((high + 2 * CAVE_GROWTH + 3 - caves::FIRST) as usize)
        } else {
            deep_end
        };
        let caves = self.caves();
        let samples = line.map(|l| caves.deep_samples(l, start.min(deep_end), deep_end));
        let sample_at = |line: &caves::CaveLine, y: i32| {
            let i = (y - caves::FIRST) as usize;
            if i < deep_end {
                samples.as_ref().expect("sampled cave lane")[i]
            } else {
                caves.sample(line, y, land.top - y, entrance)
            }
        };
        let mut turf = true;
        if let Some(line) = line {
            // Sample halo blocks before the window so the same ceiling or
            // floor gets the same attached plant after moving the frame.
            let habitat = CaveLane {
                deposits: self.deposits(),
                lane,
                x,
                z,
                patch: noise::noise(self.seed ^ 0x6411, x, z, 31),
            };
            let mut open_run = 1;
            for y in low - 2 * CAVE_GROWTH - 2..=land.top.min(high + CAVE_GROWTH) {
                let sample = sample_at(line, y);
                if sample.open() {
                    if open_run == 0
                        && y <= high + 1
                        && land.top - y > 8
                        && y - 1 > self.floor
                        && y < self.ceiling
                        && (sample.lush() || sample.karst())
                    {
                        self.cave_floor(buf, habitat, y, sample, |at| {
                            at < self.ceiling && at < land.top && sample_at(line, at).open()
                        });
                    }
                    turf &= y != land.top;
                    open_run += 1;
                } else {
                    let stone = if sample.tuff() {
                        Block::Tuff
                    } else if sample.andesite() {
                        Block::Andesite
                    } else if y < deep {
                        Block::Deepslate
                    } else {
                        Block::Stone
                    };
                    let mut rock = if DEEP { stone } else { land.block(y, stone) };
                    if open_run >= 2 && y < self.ceiling && y - 1 > self.floor && land.top - y > 8 {
                        rock = self.cave_ceiling(
                            buf,
                            habitat,
                            y,
                            open_run,
                            sample_at(line, y - 1),
                            rock,
                        );
                    }
                    self.write_lane(buf, lane, y, rock);
                    open_run = 0;
                }
            }
        }
        let sea = self.zero + SEA;
        for y in (land.top + 1).max(low)..=sea.min(high) {
            buf.blocks[(y - buf.layout.min_y()) as usize * 256 + lane] = Block::Water.token();
        }
        if turf
            && land.top > sea
            && land.top > self.floor
            && land.top + 1 < self.ceiling
            && (low..=high).contains(&(land.top + 1))
        {
            buf.blocks[(land.top + 1 - buf.layout.min_y()) as usize * 256 + lane] =
                self.plant(self.seed, x, z, land.biome).token();
        }
        if biome_lane {
            for y in (low + 2..=high).step_by(4) {
                let biome = if y < land.top - 12 {
                    let sample = sample_at(line.expect("biome below the surface"), y);
                    if sample.lush() {
                        Biome::LushCaves
                    } else if sample.karst() || sample.dripstone_biome() {
                        Biome::DripstoneCaves
                    } else {
                        land.biome
                    }
                } else {
                    land.biome
                };
                buf.biomes[(y - buf.layout.min_y()) as usize / 4 * 16 + quart] =
                    u32::from(self.biomes.id(biome));
            }
        }
    }

    fn cave_floor(
        &self,
        buf: &mut Buffer,
        habitat: CaveLane<'_>,
        y: i32,
        sample: caves::StoneSample,
        open: impl Fn(i32) -> bool,
    ) {
        let CaveLane { lane, patch, .. } = habitat;
        let h = habitat.anchor(y);
        let (substrate, plant) = if sample.lush() {
            if patch < -0.42 {
                (Block::Clay, Block::Air)
            } else {
                let plant = match h % 79 {
                    0 if patch > 0.08 => Block::Bloom,
                    1..=3 if patch > -0.05 => Block::Azalea,
                    4..=17 if patch > 0.24 => Block::Lichen,
                    18..=25 => Block::Carpet,
                    26..=33 if patch > -0.12 => Block::Fern,
                    34 if patch < 0.10 => Block::Mushroom,
                    _ => Block::Air,
                };
                (Block::Moss, plant)
            }
        } else if patch > 0.55 && h % 17 < 5 {
            (
                Block::Amethyst,
                if h.is_multiple_of(3) {
                    Block::Cluster
                } else {
                    Block::Air
                },
            )
        } else {
            let tip = patch < 0.22 && h.is_multiple_of(14);
            (
                if patch > 0.42 {
                    Block::Calcite
                } else {
                    Block::Dripstone
                },
                if tip { Block::SpikeUp } else { Block::Air },
            )
        };
        self.write_lane(buf, lane, y - 1, substrate);
        let spire = if sample.karst() && !sample.lush() && patch < 0.32 {
            habitat.dripstone_height(y, false)
        } else {
            0
        };
        if spire >= 2 {
            // Leave passage between opposing formations, even
            // when both ends are just outside this frame.
            let room = (0..spire * 2 + 1).take_while(|dy| open(y + dy)).count() as i32;
            let size = spire.min(((room - 1) / 2).max(1));
            self.grow(buf, lane, y - 1, size, Block::Dripstone, Block::SpikeUp);
        } else {
            self.grow(buf, lane, y - 1, 1, plant, plant);
        }
    }

    fn cave_ceiling(
        &self,
        buf: &mut Buffer,
        habitat: CaveLane<'_>,
        y: i32,
        open_run: i32,
        room: caves::StoneSample,
        mut rock: Block,
    ) -> Block {
        let CaveLane { lane, patch, .. } = habitat;
        if !room.lush() && !room.karst() {
            return rock;
        }
        let h = habitat.anchor(y);
        let pendant = if room.lush() && patch > -0.22 {
            rock = if patch > 0.38 {
                Block::Clay
            } else {
                Block::RootedDirt
            };
            match h % 61 {
                0..=4 if patch > 0.08 => Block::BerryVine,
                5..=11 if patch > 0.0 => Block::Vine,
                12..=19 => Block::Root,
                _ => Block::Air,
            }
        } else if room.karst() && patch < 0.35 {
            rock = if patch < -0.38 {
                Block::Calcite
            } else {
                Block::Dripstone
            };
            if h.is_multiple_of(10) {
                Block::SpikeDown
            } else {
                Block::Air
            }
        } else {
            Block::Air
        };
        let (tip, stem, wanted) = if room.karst() && !room.lush() && patch < 0.35 {
            let size = habitat.dripstone_height(y, true);
            if size > 0 {
                (Block::SpikeDown, Block::Dripstone, size)
            } else {
                (pendant, pendant, 1)
            }
        } else if matches!(pendant, Block::Vine | Block::BerryVine) {
            (pendant, Block::VineBody, 2 + ((h >> 12) % 5) as i32)
        } else {
            (pendant, pendant, 1)
        };
        if tip != Block::Air {
            let size = wanted
                .min(((open_run - 1) / 2).max(1))
                .min(y - self.floor - 1);
            self.grow(buf, lane, y, -size, stem, tip);
        }
        rock
    }

    #[inline]
    fn write_lane(&self, buf: &mut Buffer, lane: usize, y: i32, block: Block) {
        if (buf.layout.min_y()..buf.layout.max_y()).contains(&y) {
            buf.blocks[(y - buf.layout.min_y()) as usize * 256 + lane] = block.token();
        }
    }

    fn grow(
        &self,
        buf: &mut Buffer,
        lane: usize,
        anchor: i32,
        length: i32,
        stem: Block,
        head: Block,
    ) {
        let tip = anchor + length;
        if head == Block::Air
            || length == 0
            || anchor.min(tip) >= buf.layout.max_y()
            || anchor.max(tip) < buf.layout.min_y()
        {
            return;
        }
        for i in 1..=length.abs() {
            let y = anchor + i * length.signum();
            self.write_lane(buf, lane, y, if y == tip { head } else { stem });
        }
        buf.growth.push(Growth { lane, anchor, tip });
    }

    fn island_lane(&self, buf: &mut Buffer, lane: usize, x: i64, z: i64, land: Land, seed: u64) {
        let (low, high) = (buf.layout.min_y(), buf.layout.max_y() - 1);
        let bedding = land::Bedding::new(seed, x, z, land.top);
        for y in land.bottom.max(low)..=land.top.min(high) {
            if land
                .arch
                .is_some_and(|(low, high)| (low..=high).contains(&y))
            {
                continue;
            }
            let stone = bedding.stone(y);
            buf.blocks[(y - buf.layout.min_y()) as usize * 256 + lane] =
                land.block(y, stone).token();
        }
        if land.top > self.floor
            && land.top + 1 < self.ceiling
            && (low..=high).contains(&(land.top + 1))
        {
            buf.blocks[(land.top + 1 - buf.layout.min_y()) as usize * 256 + lane] =
                self.plant(seed, x, z, land.biome).token();
        }
        if lane % 4 == 2 && (lane / 16) % 4 == 2 {
            for y in (low + 2..=high).step_by(4) {
                if (land.bottom - 3..=land.top + 18).contains(&y) {
                    buf.biomes[(y - buf.layout.min_y()) as usize / 4 * 16
                        + lane / 64 * 4
                        + lane % 16 / 4] = u32::from(self.biomes.id(land.biome));
                }
            }
        }
    }
}

impl ChunkGenerator for Terrain {
    type Worker = ();
    fn worker(&self) {}
    fn proto(&self, _: &mut (), cx: i32, cz: i32) -> Proto {
        if !self.handoff.as_ref().is_some_and(handoff::Overlap::pending) {
            return Box::new(self.column(cx, cz));
        }
        let mut chunk = Chunk::with_layout(cx, cz, SHAPE.column());
        self.fill_missing_slabs(&mut chunk, [true; SLABS]);
        self.attach_sky(&mut chunk);
        Box::new(chunk)
    }
    fn finish(&self, proto: Proto) -> Chunk {
        *proto.downcast::<Chunk>().expect("Maxless terrain proto")
    }
    fn proto_block(&self, proto: &Proto, [x, y, z]: [i32; 3]) -> Option<u32> {
        Some(proto.downcast_ref::<Chunk>()?.block(x, y, z).0)
    }
    fn light_view(&self, proto: &Proto) -> Option<Chunk> {
        proto.downcast_ref::<Chunk>().cloned()
    }
    fn lod_surface(&self, _: &mut (), x: i32, z: i32) -> Option<Surface> {
        self.preview::<false>(x, z, 1).surface
    }
    fn lod_sampler(self: Arc<Self>) -> Box<dyn LodSampler> {
        Box::new(FarTerrain(self))
    }
}

struct FarTerrain(Arc<Terrain>);

impl LodSampler for FarTerrain {
    fn fork(&self) -> Option<Box<dyn LodSampler>> {
        Some(Box::new(Self(self.0.clone())))
    }
    fn sample(&mut self, x: i32, z: i32) -> Option<Surface> {
        self.0.preview::<false>(x, z, 1).surface
    }
    fn column(&mut self, x: i32, z: i32) -> Column {
        self.0.far_column(x, z)
    }
    fn reduced_column(&mut self, x: i32, z: i32, width: i32) -> Column {
        self.0.preview::<true>(x, z, width)
    }
    fn grid(&mut self, x: i32, z: i32, width: i32, side: usize) -> Vec<Column> {
        self.0.natural_grid(x, z, width, side)
    }
}

impl Terrain {
    fn far_column(&self, x: i32, z: i32) -> Column {
        self.preview::<true>(x, z, 1)
    }

    fn geology<const VOLUME: bool>(&self, x: i32, z: i32, rows: Rows) -> Column {
        if self.floor >= rows.end
            || self.ceiling < rows.start
            || (self.zero + MAINLAND_REACH < rows.start
                && !self.layers.iter().any(|l| rows.intersects(l.datum))
                && self.floor < rows.start
                && self.ceiling >= rows.end)
        {
            return Column::default();
        }
        let ground = mainland(self.seed, self.zero, i64::from(x), i64::from(z));
        let spring = (self.zero < rows.end && self.zero + 180 >= rows.start)
            .then(|| self.spring_near(x >> 4, z >> 4))
            .flatten()
            .and_then(|site| landmarks::SpringLane::at(site, x, z, ground.top));
        let (x, z) = (i64::from(x), i64::from(z));
        // The native generator relaxes only the upper thirteen rows.
        // If all thirteen are air, carry direct sunlight down to the
        // exposed floor. Probe in the mainland's own coordinate frame:
        // a vertical cut can include the floor without the rim.
        const DEPTH: i32 = 64;
        let entrance = spring.is_none()
            && ground.top >= rows.start
            && ground.top - DEPTH < rows.end
            && ground.top > self.floor
            && ground.top - DEPTH < self.ceiling
            && self.entrances(ground, x, z);
        let mut throat = ground.top - 12;
        let mut surface = ground.top;
        let mut mouth = [Block::Air; DEPTH as usize + 1];
        let mut line = None;
        if entrance {
            // Entrance candidates are at least six blocks above the
            // sea, so these samples stay inside the mainland lattice.
            let caves = if self.zero == 0 {
                self.caves()
            } else {
                self.mouths
                    .get_or_init(|| Box::new(Caves::new(self.seed, &BigInt::ZERO)))
            };
            let column = caves.line(x, z);
            let deep = self.zero + (8. * noise::noise(self.seed ^ 907, x, z, 47)) as i32;
            surface = ground.top - DEPTH - 1;
            for d in 0..=DEPTH {
                let y = ground.top - d;
                let sample = caves.sample(&column, y - self.zero, d, true);
                if !sample.open() {
                    let rock = if sample.tuff() {
                        Block::Tuff
                    } else if sample.andesite() {
                        Block::Andesite
                    } else if y < deep {
                        Block::Deepslate
                    } else {
                        Block::Stone
                    };
                    mouth[(DEPTH - d) as usize] = ground.block(y, rock);
                    surface = surface.max(y);
                }
                // A closed roof still shades the cavity beneath it.
                // Include two supporting rows beneath the first solid.
                if d >= 12 && y <= surface - 2 {
                    break;
                }
            }
            throat = throat.min(surface - 2).max(ground.top - DEPTH);
            if self.zero == 0 {
                line = Some(column);
            }
        }
        let mut out = Column {
            spans: Spans::new(),
            surface: None,
        };
        let lit = (surface - 2).max(throat);
        let mut emit_run = |low: i32, high: i32, block: Block, biome: Biome, sky: u16| {
            let edge = i32::from(block != Block::Bedrock);
            let low = low.max(rows.start).max(self.floor + edge);
            let high = high.min(rows.end - 1).min(self.ceiling - edge);
            if low > high {
                return;
            }
            let state = BlockStateId(self.mat.id(block));
            let biome = self.biomes.id(biome);
            // Light belongs to an altitude, independent of where the current
            // window clips the top of a long span such as a spring bank.
            let mut emit = |low: i32, high: i32, light: u16| {
                // A stone cap can match its underlying rock. Use the
                // same contiguous runs as a view assembled from bands.
                out.push(Span {
                    min: low as i16,
                    max: (high + 1) as i16,
                    state,
                    biome,
                    light: (light & 0xff00) | (light & 0xff).min(sky),
                });
            };
            if block == Block::Lava {
                emit(low, high, 0xf000 | self.far_sky.light(low));
            } else {
                if low < lit {
                    emit(low, high.min(lit - 1), 0);
                }
                if high >= lit {
                    self.far_sky.surface(low.max(lit), high, emit);
                }
            }
            if block == Block::Water {
                if let Some(surface) = &mut out.surface {
                    surface.water = Some((high + 1, state));
                }
            } else {
                out.surface = Some(Surface {
                    height: high + 1,
                    state,
                    biome,
                    water: None,
                });
            }
        };
        let mut shade = daylight::MainlandShade::default();
        let mut span = |low: i32, high: i32, block: Block, biome: Biome| {
            let sky = if low <= high && high >= lit && high >= rows.start && low < rows.end {
                // Measure the whole water column before clipping to a grid
                // slice. The surface may be in a different cache entry.
                let cap = if spring.is_none() && high == ground.top {
                    daylight::bed_sky((self.zero + SEA).min(self.ceiling - 1) - high)
                } else {
                    0xf0
                };
                shade.limit(self, x, z, high, cap)
            } else {
                0xf0
            };
            emit_run(low, high, block, biome, sky)
        };
        span(self.floor, self.floor, Block::Bedrock, ground.biome);
        // Sample the same eight-block groups whether or not this slice
        // contains the surface. A pure surface lookup can skip the caves
        // when the overlying skin already supplies the highest solid.
        let spring_base = spring.map_or(i32::MAX, |s| s.base.min(ground.top));
        // Outside a mouth, Caves::sample seals the top four rows. Keep
        // that material boundary independent of the three sunlit rows.
        let surface_start = if entrance { throat } else { ground.top - 3 };
        let rock_end = (rows.end - 1).min(surface_start - 1).min(spring_base - 1);
        if rock_end.min(self.ceiling - 1) >= rows.start.max(self.floor + 1)
            && (VOLUME || surface_start > MAX || entrance)
        {
            let caves = self.caves();
            let line = line.unwrap_or_else(|| caves.line(x, z));
            let mut start = rows.start;
            let mut previous = Block::Air;
            for low in (rows.start..=rock_end).step_by(8) {
                let y = low + 4;
                let sample = caves.sample(&line, y, ground.top - y, false);
                let block = if sample.open() {
                    Block::Air
                } else if y < self.zero {
                    Block::Deepslate
                } else {
                    Block::Stone
                };
                if block != previous {
                    if previous != Block::Air {
                        span(start, low - 1, previous, ground.biome);
                    }
                    start = low;
                    previous = block;
                }
            }
            if previous != Block::Air {
                span(start, rock_end, previous, ground.biome);
            }
        }
        if entrance {
            let mut y = throat;
            let start = (throat - ground.top + DEPTH) as usize;
            for run in mouth[start..].chunk_by(|a, b| a == b) {
                let end = y + run.len() as i32;
                if run[0] != Block::Air {
                    span(y, end - 1, run[0], ground.biome);
                }
                y = end;
            }
        } else {
            // Land::block changes at the surface and one row below it
            // (snow). Keep the coarse stone fallback beneath the soil.
            let mut low = surface_start.max(rows.start);
            let end = ground.top.min(spring_base - 1).min(rows.end - 1);
            for limit in [ground.top - 1, ground.top, ground.top + 1] {
                if low > end {
                    break;
                }
                let high = (limit - 1).min(end);
                if low <= high {
                    span(low, high, ground.block(low, Block::Stone), ground.biome);
                    low = high + 1;
                }
            }
        }
        if let Some(s) = spring {
            span(spring_base, s.top - 1, s.rim, ground.biome);
            span(s.top, s.top, s.surface, ground.biome);
        } else {
            span(ground.top + 1, self.zero + SEA, Block::Water, ground.biome);
        }
        for layer in &self.layers {
            if rows.intersects(layer.datum)
                && let Some(land) = layer.land(x, z)
            {
                if land.top < rows.start || land.bottom >= rows.end {
                    continue;
                }
                let bedding = land::Bedding::new(layer.seed, x, z, land.top);
                let underside = shade.underside(*layer, x, z);
                // Split at changes in native material, preserving the real
                // passage through the cliff. The side mesher can still
                // brighten an open wall from the adjacent sunlit column.
                let mut rock = |mut low: i32, end: i32| {
                    for limit in [
                        bedding.base,
                        bedding.base + 2,
                        land.top - 3,
                        land.top - 1,
                        land.top,
                        land.top + 1,
                    ] {
                        let high = (limit - 1).min(end);
                        if low <= high {
                            let block = land.block(low, bedding.stone(low));
                            let sky = if low < land.top - 3 { underside } else { 0xf0 };
                            emit_run(low, high, block, land.biome, sky);
                            low = high + 1;
                        }
                        if low > end {
                            break;
                        }
                    }
                };
                if let Some((lo, hi)) = land.arch {
                    rock(land.bottom, lo - 1);
                    rock(hi + 1, land.top);
                } else {
                    rock(land.bottom, land.top);
                }
            }
        }
        if self.ceiling != self.floor {
            emit_run(
                self.ceiling,
                self.ceiling,
                Block::Bedrock,
                ground.biome,
                0xf0,
            );
        }
        out
    }
}
