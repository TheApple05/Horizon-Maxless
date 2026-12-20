use horizon_world::registry::BlockRegistry;

macro_rules! block_palette {
    ($($variant:ident => $id:literal),+ $(,)?) => {
        #[derive(Copy, Clone, Eq, PartialEq)]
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
}

#[derive(Clone)]
pub struct Materials {
    blocks: [u32; NAMES.len()],
    // Trunks generate in world space, so leaves on either side of a chunk
    // boundary start at the correct distance from the supporting wood.
    leaves: [[u32; 6]; 3],
}

#[derive(Clone, Copy)]
pub enum Tree {
    Oak,
    Birch,
    Spruce,
}

impl Tree {
    pub fn trunk(self) -> Block {
        match self {
            Tree::Oak => Block::OakLog,
            Tree::Birch => Block::BirchLog,
            Tree::Spruce => Block::SpruceLog,
        }
    }
}

impl Materials {
    pub fn load(registry: &BlockRegistry) -> crate::Result<Self> {
        let mut blocks = [0; NAMES.len()];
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
        let mut leaves = [[0; 6]; 3];
        for (row, name) in leaves.iter_mut().zip([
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
        Ok(Self { blocks, leaves })
    }

    #[inline]
    pub fn id(&self, block: Block) -> u32 {
        self.blocks[block as usize]
    }

    pub fn leaf(&self, species: Tree, distance: i32) -> u32 {
        self.leaves[species as usize][(distance.clamp(1, 6) - 1) as usize]
    }

    #[cfg(test)]
    pub fn for_test() -> Self {
        Self {
            blocks: std::array::from_fn(|i| i as u32),
            leaves: std::array::from_fn(|t| {
                std::array::from_fn(|i| (NAMES.len() + t * 6 + i) as u32)
            }),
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

#[derive(Clone)]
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
    #[ignore = "requires HORIZON_MAXLESS_TEST_RESOURCES pointing at prepared game assets"]
    fn generated_palette_transmits_exactly_the_native_skylight_edges() {
        let root = std::path::PathBuf::from(
            std::env::var_os("HORIZON_MAXLESS_TEST_RESOURCES").expect("prepared game assets"),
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
        for &above in mat.blocks.iter().chain(mat.leaves.iter().flatten()) {
            for &below in mat.blocks.iter().chain(mat.leaves.iter().flatten()) {
                assert_eq!(
                    !t.transmits_sky(below),
                    tables.stops_sky_ray(above, below),
                    "skylight edge {above} -> {below}"
                );
            }
        }
    }
}
