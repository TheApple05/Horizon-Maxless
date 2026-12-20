//! Native terrain for Maxless windows. Every field, feature and palette cell
//! has a world-space address. Shifting the local window changes only the
//! resident slice of the world.
mod caves;
mod daylight;
mod features;
mod land;
mod materials;
mod noise;
#[cfg(test)]
mod tests;

use crate::{
    chunk::{BIOME_STRATEGY, Chunk, LevelShape, Section},
    lod::{Column, Span, Spans, Surface},
    streaming::{ChunkGenerator, LodSampler, Proto},
};
use caves::Caves;
use horizon_core::paletted::PalettedContainer;
use horizon_world::registry::{BlockRegistry, BlockStateId};
use land::{Land, SEA, SkyLayer, mainland};
use materials::{Biome, BiomeIds, Block, Materials};
use noise::{altitude_seed, at, local, mix, split};
use num_bigint::{BigInt, Sign};
use std::sync::Arc;

const MIN: i32 = -64;
const MAX: i32 = 319;
const MAINLAND_REACH: i32 = 200;
const FIRST_ISLAND: i32 = 230;
// Includes the keel below an island and the trees and biome halo above it.
const ISLAND_REACH: i32 = 130;
const HEIGHT: usize = (MAX - MIN + 1) as usize;

pub struct Terrain {
    seed: u64,
    /// Local height of absolute Y=0, saturated outside the generation halo.
    zero: i32,
    floor: i32,
    ceiling: i32,
    structures: bool,
    layers: Vec<SkyLayer>,
    caves: Caves,
    // Includes one section below and above the window for cross-face veins.
    section_seeds: Vec<u64>,
    geode_seeds: Vec<u64>,
    mat: Materials,
    biomes: BiomeIds,
    daylight: daylight::Daylight,
}

struct Buffer {
    x: i64,
    z: i64,
    blocks: Vec<u32>,
    biomes: Vec<u32>,
}

impl Buffer {
    fn new(cx: i32, cz: i32, plains: u16) -> Self {
        Self {
            x: i64::from(cx) * 16,
            z: i64::from(cz) * 16,
            blocks: vec![0; HEIGHT * 256],
            biomes: vec![u32::from(plains); HEIGHT / 4 * 16],
        }
    }

    #[inline]
    fn near(&self, x: i64, z: i64, halo: i64) -> bool {
        (self.x - halo..=self.x + 15 + halo).contains(&x)
            && (self.z - halo..=self.z + 15 + halo).contains(&z)
    }

    fn index(&self, x: i64, y: i32, z: i64) -> Option<usize> {
        (self.near(x, z, 0) && (MIN..=MAX).contains(&y))
            .then(|| (y - MIN) as usize * 256 + (z - self.z) as usize * 16 + (x - self.x) as usize)
    }

    fn into_chunk(self, cx: i32, cz: i32) -> Chunk {
        let mut sections = self
            .blocks
            .as_chunks::<4096>()
            .0
            .iter()
            .zip(self.biomes.as_chunks::<64>().0)
            .map(|(blocks, biomes)| {
                let mut section = Section::default();
                if !blocks.iter().all(|&v| v == 0) {
                    section.blocks = Section::from_blocks(blocks);
                }
                section.biomes = if biomes.iter().all(|&v| v == biomes[0]) {
                    PalettedContainer::new(BIOME_STRATEGY, biomes[0])
                } else {
                    PalettedContainer::from_values(BIOME_STRATEGY, biomes)
                };
                section
            })
            .collect();
        Chunk::from_sections(cx, cz, LevelShape::OVERWORLD.column(), &mut sections)
    }
}

impl Terrain {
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
        let seed = mix(seed as u64 ^ 0x6d61_786c_6573_7301);
        let zero = local(&BigInt::from(0), origin);
        let floor = settings
            .floor
            .as_ref()
            .map_or(-2_000_000, |y| local(y, origin));
        let ceiling = settings
            .ceiling
            .as_ref()
            .map_or(2_000_000, |y| local(y, origin));
        let spacing = settings.spacing as i32;
        // The first island belt floats above the Overworld hills. Include
        // the whole halo of an island and its tallest tree, even on a shift
        // whose upper or lower edge cuts through that feature.
        const HALO: i32 = 160;
        let (start, rem) = split(&(origin + MIN - HALO - FIRST_ISLAND), spacing);
        let mut layers = Vec::new();
        for i in 0..=(rem + MAX - MIN + 2 * HALO) / spacing {
            let index = &start + i;
            if index.sign() == Sign::Minus {
                continue;
            }
            let layer_seed = altitude_seed(seed ^ 857, &index);
            let nominal = MIN - HALO - rem + i * spacing;
            let drift = (spacing / 16).min(24);
            let datum = nominal + ((layer_seed >> 17) % (2 * drift + 1) as u64) as i32 - drift;
            // Floor division also returns the previous belt in a long gap.
            // Even its lowest keel, highest tree and sky biome halo are
            // contained within 130 blocks of its displaced datum.
            if datum + ISLAND_REACH < MIN || datum - ISLAND_REACH > MAX {
                continue;
            }
            layers.push(SkyLayer {
                seed: layer_seed,
                datum,
                spacing,
                first: index == BigInt::from(0),
            });
        }
        let (section, remainder) = split(&(origin - 80), 16);
        debug_assert_eq!(remainder, 0, "Maxless origins align to sections");
        let section_seeds = (0..26)
            .map(|i| altitude_seed(seed ^ 1543, &(&section + i)))
            .collect();
        let (geode_grid, _) = split(&(origin - 128), 64);
        let geode_seeds = (0..8)
            .map(|i| altitude_seed(seed ^ 1619, &(&geode_grid + i)))
            .collect();
        Self {
            seed,
            zero,
            floor,
            ceiling,
            structures: settings.structures,
            layers,
            caves: Caves::new(seed, origin),
            section_seeds,
            geode_seeds,
            mat,
            biomes,
            daylight: daylight::Daylight::default(),
        }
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
        ground.top - self.zero > SEA + 5
            && x.unsigned_abs().max(z.unsigned_abs()) > 24
            && noise::noise(self.seed ^ 877, x, z, 91) > 0.21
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
        // The continental climate extends through empty sky. Only its sixteen
        // biome sample columns can affect a frame above all mainland blocks.
        let above_mainland = self.zero + MAINLAND_REACH < MIN;
        if above_mainland && self.layers.is_empty() && self.floor < MIN && self.ceiling > MAX {
            // Every section contains exactly the same air and climate. Share
            // that section until a later block or light edit takes a copy.
            let plane = self.sky_biomes(cx, cz);
            let cells: [u32; 64] = std::array::from_fn(|i| plane[i % 16]);
            let section = Section {
                biomes: PalettedContainer::from_values(BIOME_STRATEGY, &cells),
                ..Section::default()
            };
            let mut shared = [Arc::new(section)];
            crate::chunk::share_uniform(&mut shared);
            let mut chunk = Chunk::empty(cx, cz);
            let [section] = shared;
            chunk.sections.fill(section);
            return chunk;
        }
        let mut buf = Buffer::new(cx, cz, self.biomes.id(Biome::Plains));
        if self.floor <= MAX && self.ceiling >= MIN {
            if above_mainland {
                let plane = self.sky_biomes(cx, cz);
                for cells in buf.biomes.as_chunks_mut::<16>().0 {
                    cells.copy_from_slice(&plane);
                }
            }
            let mut has_rock = false;
            for iz in 0..16 {
                let mut cave_row = None;
                for ix in 0..16 {
                    let (x, z) = (buf.x + ix as i64, buf.z + iz as i64);
                    let lane = iz * 16 + ix;
                    if !above_mainland {
                        let ground = mainland(self.seed, self.zero, x, z);
                        has_rock |= ground.top >= MIN;
                        let line = if ground.top >= MIN - 1 {
                            Some(&cave_row.get_or_insert_with(|| self.caves.row(buf.x, z))[ix])
                        } else {
                            None
                        };
                        if self.zero > MAX + 16 {
                            self.ground_lane::<true>(&mut buf, lane, x, z, ground, line);
                        } else {
                            self.ground_lane::<false>(&mut buf, lane, x, z, ground, line);
                        }
                    }
                    for layer in &self.layers {
                        if let Some(land) = layer.land(x, z) {
                            has_rock |= land.top >= MIN && land.bottom <= MAX;
                            self.island_lane(&mut buf, lane, x, z, land, layer.seed);
                        }
                    }
                }
            }
            if has_rock {
                self.ores(&mut buf, cx, cz);
                self.geodes(&mut buf);
            }
            if (MIN - 180..=MAX).contains(&self.zero) {
                self.features(&mut buf, None);
            }
            for layer in &self.layers {
                self.features(&mut buf, Some(*layer));
            }
            for y in MIN..=MAX {
                if y < self.floor || y > self.ceiling || y == self.floor || y == self.ceiling {
                    let value = if y == self.floor || y == self.ceiling {
                        self.mat.id(Block::Bedrock)
                    } else {
                        0
                    };
                    let row = (y - MIN) as usize * 256;
                    buf.blocks[row..row + 256].fill(value);
                }
            }
        }
        buf.into_chunk(cx, cz)
    }

    fn sky_biomes(&self, cx: i32, cz: i32) -> [u32; 16] {
        std::array::from_fn(|i| {
            let x = i64::from(cx) * 16 + (i % 4 * 4 + 2) as i64;
            let z = i64::from(cz) * 16 + (i / 4 * 4 + 2) as i64;
            u32::from(self.biomes.id(mainland(self.seed, self.zero, x, z).biome))
        })
    }

    fn ground_lane<const DEEP: bool>(
        &self,
        buf: &mut Buffer,
        lane: usize,
        x: i64,
        z: i64,
        land: Land,
        line: Option<&caves::CaveLine>,
    ) {
        let biome_lane = (lane % 16) % 4 == 2 && (lane / 16) % 4 == 2;
        let quart = (lane / 64) * 4 + (lane % 16) / 4;
        let entrance = !DEEP && self.entrances(land, x, z);
        let deep = if DEEP {
            MAX + 1
        } else {
            self.zero + (8.0 * noise::noise(self.seed ^ 907, x, z, 47)) as i32
        };
        let mut previous_rock = false;
        let mut turf = true;
        if let Some(line) = line {
            for y in MIN - 1..=land.top.min(MAX + 1) {
                let depth = if DEEP { 16 } else { land.top - y };
                let sample = self.caves.sample(line, y, depth, entrance);
                let i = ((y - MIN).max(0) as usize * 256) + lane;
                if sample.open {
                    // Decorate the actual cave floor. Its voxel and the one
                    // above it can live in different resident windows.
                    if previous_rock && sample.lush && land.top - y > 5 {
                        if (MIN..=MAX).contains(&(y - 1)) {
                            buf.blocks[i - 256] = self.mat.id(Block::Moss);
                        }
                        let section = (y + 80) as usize / 16;
                        let h = at(self.section_seeds[section] ^ y.rem_euclid(16) as u64, x, z);
                        if (MIN..=MAX).contains(&y) {
                            buf.blocks[i] = self.mat.id(match h % 113 {
                                0 | 1 => Block::Glow,
                                2..=6 => Block::Mushroom,
                                _ => Block::Air,
                            });
                        }
                    }
                    if y == land.top {
                        turf = false;
                    }
                } else if (MIN..=MAX).contains(&y) {
                    let stone = if sample.band > 0.68 {
                        Block::Tuff
                    } else if sample.band < -0.68 {
                        Block::Andesite
                    } else if y < deep {
                        Block::Deepslate
                    } else {
                        Block::Stone
                    };
                    buf.blocks[i] = self.mat.id(if DEEP { stone } else { land.block(y, stone) });
                }
                previous_rock = !sample.open;
            }
        }
        let sea = self.zero + SEA;
        for y in (land.top + 1).max(MIN)..=sea.min(MAX) {
            buf.blocks[(y - MIN) as usize * 256 + lane] = self.mat.id(Block::Water);
        }
        if turf && land.top > sea && (MIN..=MAX).contains(&(land.top + 1)) {
            buf.blocks[(land.top + 1 - MIN) as usize * 256 + lane] =
                self.mat.id(self.plant(self.seed, x, z, land.biome));
        }
        if biome_lane {
            for y in (MIN + 2..=MAX).step_by(4) {
                let biome = if y < land.top - 12 {
                    let sample = self.caves.sample(
                        line.expect("biome below the surface"),
                        y,
                        land.top - y,
                        entrance,
                    );
                    if sample.lush {
                        Biome::LushCaves
                    } else if sample.band < -0.4 {
                        Biome::DripstoneCaves
                    } else {
                        land.biome
                    }
                } else {
                    land.biome
                };
                buf.biomes[(y - MIN) as usize / 4 * 16 + quart] = u32::from(self.biomes.id(biome));
            }
        }
    }

    fn island_lane(&self, buf: &mut Buffer, lane: usize, x: i64, z: i64, land: Land, seed: u64) {
        let vein = at(seed ^ 7963, x.div_euclid(5), z.div_euclid(5));
        for y in land.bottom.max(MIN)..=land.top.min(MAX) {
            let stone = if vein.is_multiple_of(7) && y <= land.bottom + 2 {
                Block::Calcite
            } else if vein.is_multiple_of(5) {
                Block::Andesite
            } else {
                Block::Stone
            };
            buf.blocks[(y - MIN) as usize * 256 + lane] = self.mat.id(land.block(y, stone));
        }
        if (MIN..=MAX).contains(&(land.top + 1)) {
            buf.blocks[(land.top + 1 - MIN) as usize * 256 + lane] =
                self.mat.id(self.plant(seed, x, z, land.biome));
        }
        if lane % 4 == 2 && (lane / 16) % 4 == 2 {
            for y in (MIN + 2..=MAX).step_by(4) {
                if (land.bottom - 3..=land.top + 18).contains(&y) {
                    buf.biomes[(y - MIN) as usize / 4 * 16 + lane / 64 * 4 + lane % 16 / 4] =
                        u32::from(self.biomes.id(land.biome));
                }
            }
        }
    }
}

impl ChunkGenerator for Terrain {
    type Worker = ();
    fn worker(&self) {}
    fn proto(&self, _: &mut (), cx: i32, cz: i32) -> Proto {
        Box::new(self.column(cx, cz))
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
        self.far_column(x, z).surface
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
        self.0.far_column(x, z).surface
    }
    fn column(&mut self, x: i32, z: i32) -> Column {
        self.0.far_column(x, z)
    }
}

impl Terrain {
    fn far_column(&self, x: i32, z: i32) -> Column {
        let (x, z) = (i64::from(x), i64::from(z));
        let mut out = Column {
            spans: Spans::new(),
            surface: None,
        };
        let ground = mainland(self.seed, self.zero, x, z);
        let mut span = |low: i32, high: i32, block: Block, biome: Biome| {
            let edge = i32::from(block != Block::Bedrock);
            let low = low.max(MIN).max(self.floor + edge);
            let high = high.min(MAX).min(self.ceiling - edge);
            if low > high {
                return;
            }
            let state = BlockStateId(self.mat.id(block));
            let biome = self.biomes.id(biome);
            out.spans.push(Span {
                min: low as i16,
                max: (high + 1) as i16,
                state,
                biome,
                light: if high < ground.top - 4 { 0 } else { 0xf0 },
            });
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
        span(self.floor, self.floor, Block::Bedrock, ground.biome);
        if ground.top > MAX {
            // From inside a deep cavern, distant passages should stay open.
            // Eight-block slices resolve their major walls and chambers.
            let line = self.caves.line(x, z);
            let mut start = MIN;
            let mut previous = Block::Air;
            for low in (MIN..=MAX).step_by(8) {
                let y = low + 4;
                let sample = self.caves.sample(&line, y, ground.top - y, false);
                let block = if sample.open {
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
                span(start, MAX, previous, ground.biome);
            }
        } else if ground.top >= MIN {
            span(MIN, ground.top - 3, Block::Stone, ground.biome);
            span(ground.top - 2, ground.top, ground.skin, ground.biome);
        }
        span(ground.top + 1, self.zero + SEA, Block::Water, ground.biome);
        for layer in &self.layers {
            if let Some(land) = layer.land(x, z) {
                span(land.bottom, land.top - 2, Block::Stone, land.biome);
                span(land.top - 1, land.top, land.skin, land.biome);
            }
        }
        if self.ceiling != self.floor {
            span(self.ceiling, self.ceiling, Block::Bedrock, ground.biome);
        }
        out
    }
}
