use crate::chunk::Section;
use horizon_core::paletted::PalettedContainer;
use horizon_world::registry::BlockRegistry;

macro_rules! block_palette {
    ($($variant:ident => $id:literal),+ $(,)?) => {
        #[derive(Copy, Clone, Eq, PartialEq)]
        #[repr(u8)]
        pub enum Block { $($variant),+ }
        const NAMES: &[&str] = &[$(concat!("minecraft:", $id)),+];
    };
}
block_palette! {
    Air => "air", Bedrock => "bedrock", Stone => "stone", Deepslate => "deepslate",
    Andesite => "andesite", Tuff => "tuff", Calcite => "calcite", Moss => "moss_block",
    Grass => "grass_block", Dirt => "dirt", Podzol => "podzol", Snow => "snow_block",
    Sand => "sand", Sandstone => "sandstone", Gravel => "gravel", Water => "water",
    OakLog => "oak_log", BirchLog => "birch_log", SpruceLog => "spruce_log",
    ShortGrass => "short_grass", Fern => "fern", Poppy => "poppy",
    Dandelion => "dandelion", Cornflower => "cornflower", OxeyeDaisy => "oxeye_daisy",
    Mushroom => "red_mushroom", Amethyst => "amethyst_block",
    Clay => "clay", RootedDirt => "rooted_dirt", Root => "hanging_roots",
    BerryVine => "cave_vines", Vine => "cave_vines", VineBody => "cave_vines_plant", Lichen => "glow_lichen", Carpet => "moss_carpet",
    Azalea => "azalea", Bloom => "flowering_azalea", Dripstone => "dripstone_block",
    SpikeUp => "pointed_dripstone", SpikeDown => "pointed_dripstone",
    Cluster => "amethyst_cluster",
    Bricks => "stone_bricks", MossyBricks => "mossy_stone_bricks", Cobble => "cobblestone",
    Coal => "coal_ore", Copper => "copper_ore", Iron => "iron_ore",
    Gold => "deepslate_gold_ore", Lapis => "deepslate_lapis_ore",
    Redstone => "deepslate_redstone_ore", Diamond => "deepslate_diamond_ore",
    Lava => "lava", Basalt => "basalt", Chiseled => "chiseled_stone_bricks", Cracked => "cracked_stone_bricks",
    FrameNorth => "end_portal_frame", FrameSouth => "end_portal_frame",
    FrameEast => "end_portal_frame", FrameWest => "end_portal_frame",
}

// Zero denotes untouched air. Explicit block and leaf states follow it.
const LEAF_STATES: usize = 3 * 6;
const TOKEN_COUNT: usize = 1 + NAMES.len() + LEAF_STATES;
const _: () = assert!(TOKEN_COUNT <= 256);
impl Block {
    pub fn token(self) -> u8 {
        self as u8 + 1
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Materials {
    states: [u32; TOKEN_COUNT],
}

#[derive(Clone, Copy)]
pub enum Tree {
    Oak,
    Birch,
    Spruce,
}

impl Tree {
    pub fn leaf_token(self, distance: i32) -> u8 {
        (1 + NAMES.len() + self as usize * 6 + (distance.clamp(1, 6) - 1) as usize) as u8
    }

    pub fn trunk(self) -> Block {
        match self {
            Tree::Oak => Block::OakLog,
            Tree::Birch => Block::BirchLog,
            Tree::Spruce => Block::SpruceLog,
        }
    }
}

impl Materials {
    /// Adjacent bands share the renderer's immutable registry. Keep one
    /// resolved palette, replacing it if a subsequent world uses another.
    pub(super) fn for_lod(registry: &'static BlockRegistry) -> crate::Result<Self> {
        type Entry = Option<(&'static BlockRegistry, Materials)>;
        static LAST: std::sync::Mutex<Entry> = std::sync::Mutex::new(None);
        let mut last = LAST.lock().expect("Maxless material palette");
        if let Some((previous, palette)) = &*last
            && std::ptr::eq(*previous, registry)
        {
            return Ok(palette.clone());
        }
        let palette = Self::load(registry)?;
        *last = Some((registry, palette.clone()));
        Ok(palette)
    }

    pub fn load(registry: &BlockRegistry) -> crate::Result<Self> {
        let mut states = [0; TOKEN_COUNT];
        let (blocks, leaves) = states[1..].split_at_mut(NAMES.len());
        for (state, name) in blocks.iter_mut().zip(NAMES) {
            *state = registry
                .default_state(name)
                .ok_or_else(|| format!("Maxless terrain needs block {name}"))?
                .0;
        }
        for (block, properties) in [
            (Block::BerryVine, &[("age", "25"), ("berries", "true")][..]),
            (Block::Vine, &[("age", "25"), ("berries", "false")][..]),
            (
                Block::FrameNorth,
                &[("eye", "false"), ("facing", "north")][..],
            ),
            (
                Block::FrameSouth,
                &[("eye", "false"), ("facing", "south")][..],
            ),
            (
                Block::FrameEast,
                &[("eye", "false"), ("facing", "east")][..],
            ),
            (
                Block::FrameWest,
                &[("eye", "false"), ("facing", "west")][..],
            ),
            (
                Block::Lichen,
                &[
                    ("down", "true"),
                    ("east", "false"),
                    ("north", "false"),
                    ("south", "false"),
                    ("up", "false"),
                    ("waterlogged", "false"),
                    ("west", "false"),
                ][..],
            ),
            (
                Block::SpikeUp,
                &[
                    ("thickness", "tip"),
                    ("vertical_direction", "up"),
                    ("waterlogged", "false"),
                ][..],
            ),
            (
                Block::SpikeDown,
                &[
                    ("thickness", "tip"),
                    ("vertical_direction", "down"),
                    ("waterlogged", "false"),
                ][..],
            ),
        ] {
            let name = NAMES[block as usize];
            blocks[block as usize] = registry
                .id_by_properties(name, properties)
                .ok_or_else(|| format!("Missing Maxless terrain state {name} {properties:?}"))?
                .0;
        }
        for (row, name) in leaves.as_chunks_mut::<6>().0.iter_mut().zip([
            "minecraft:oak_leaves",
            "minecraft:birch_leaves",
            "minecraft:spruce_leaves",
        ]) {
            for (i, state) in row.iter_mut().enumerate() {
                let distance = (i + 1).to_string();
                *state = registry
                    .id_by_properties(
                        name,
                        &[
                            ("distance", distance.as_str()),
                            ("persistent", "false"),
                            ("waterlogged", "false"),
                        ],
                    )
                    .ok_or_else(|| format!("Maxless terrain needs {name} at distance {distance}"))?
                    .0;
            }
        }
        Ok(Self { states })
    }

    #[inline]
    pub fn id(&self, block: Block) -> u32 {
        self.state(block.token())
    }

    pub fn state(&self, token: u8) -> u32 {
        self.states[usize::from(token)]
    }

    /// A generated X row occupies one packed word as long as its section has at
    /// most 16 states. Reuse identical rows and keep first-occurrence palette order.
    pub fn pack_blocks(&self, blocks: &[u8; 4096]) -> PalettedContainer {
        let strategy = crate::chunk::block_strategy();
        let first = blocks[0];
        if blocks.iter().all(|&b| b == first) {
            return PalettedContainer::new(strategy, self.state(first));
        }
        let mut palette = Vec::with_capacity(16);
        let mut slots = [u8::MAX; 256];
        let rows = blocks.as_chunks::<16>().0;
        for (i, row) in rows.iter().enumerate() {
            if i > 0 && row == &rows[i - 1] {
                continue;
            }
            for &token in row {
                let slot = &mut slots[usize::from(token)];
                if *slot != u8::MAX {
                    continue;
                }
                let state = self.state(token);
                let id = palette.iter().position(|&b| b == state).unwrap_or_else(|| {
                    palette.push(state);
                    palette.len() - 1
                });
                if id == 16 {
                    return Section::from_blocks(&blocks.map(|token| self.state(token)));
                }
                *slot = id as u8;
            }
        }
        if palette.len() == 1 {
            return PalettedContainer::new(strategy, palette[0]);
        }
        let mut words = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let word = if i > 0 && row == &rows[i - 1] {
                words[i - 1]
            } else if i >= 16 && row == &rows[i - 16] {
                words[i - 16]
            } else {
                u64::from_le_bytes(std::array::from_fn(|p| {
                    slots[usize::from(row[2 * p])] | slots[usize::from(row[2 * p + 1])] << 4
                }))
            };
            words.push(word);
        }
        palette.shrink_to_fit();
        PalettedContainer::from_wire(strategy, 4, palette, words)
            .expect("generated four-bit section")
    }

    #[cfg(test)]
    pub fn for_test() -> Self {
        Self {
            states: std::array::from_fn(|i| i.saturating_sub(1) as u32),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Biome {
    Plains,
    Meadow,
    Forest,
    Birch,
    Taiga,
    Beach,
    Ocean,
    Peaks,
    LushCaves,
    DripstoneCaves,
    Stony,
}
const BIOMES: [&str; 11] = [
    "minecraft:plains",
    "minecraft:meadow",
    "minecraft:forest",
    "minecraft:birch_forest",
    "minecraft:taiga",
    "minecraft:beach",
    "minecraft:ocean",
    "minecraft:frozen_peaks",
    "minecraft:lush_caves",
    "minecraft:dripstone_caves",
    "minecraft:stony_peaks",
];

#[derive(Clone, PartialEq, Eq)]
pub struct BiomeIds([u16; BIOMES.len()]);
impl BiomeIds {
    pub fn load(biomes: &crate::biome::Biomes) -> Self {
        Self(BIOMES.map(|name| biomes.id(name)))
    }

    pub fn id(&self, biome: Biome) -> u16 {
        self.0[biome as usize]
    }

    #[cfg(test)]
    pub fn for_test() -> Self {
        Self(std::array::from_fn(|i| i as u16))
    }
}
#[cfg(test)]
mod registry_tests {
    use super::*;

    #[test]
    #[ignore = "daily"]
    fn generated_palette_transmits_exactly_the_native_skylight_edges() {
        let root = std::path::PathBuf::from(
            std::env::var_os("HORIZON_TEST_RESOURCES").expect("prepared game assets"),
        );
        let registry = horizon_world::level::data::load_registry(&root).unwrap();
        let facts = crate::blocks::BlockFacts::load(&root, &registry).unwrap();
        let tables = crate::light::LightTables::load(&root, &registry, &facts).unwrap();
        let mat = Materials::load(&registry).unwrap();
        let t = super::super::Terrain::with_materials(
            671233,
            &0.into(),
            &crate::maxless::Settings {
                floor: None,
                ceiling: None,
                structures: true,
                spacing: 512,
            },
            mat.clone(),
            BiomeIds::for_test(),
        );
        for &above in &mat.states {
            for &below in &mat.states {
                assert_eq!(
                    t.stops_generated_sky(above, below),
                    tables.stops_sky_ray(above, below),
                    "skylight edge {above} -> {below}"
                );
            }
        }
    }
}
