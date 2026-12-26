//! Exposed voxel-column faces, merged without changing their block-scale UVs.
#[cfg(test)]
use super::Column;
use super::{Span, Spans, TileKey, reuse::Previous};
mod parts;
mod tint;
use crate::{
    fast_hash::{FxHashMap, FxHashSet},
    mesher::{OPAQUE_LAYER, SectionMesh, TerrainVertex, as_fluid},
    streaming::WorkerContext,
};
use horizon_assets::model::Direction;
use horizon_core::position::BlockPos;
use horizon_world::registry::BlockStateId;
use tint::TileTints;

const CELLS: usize = 16;

pub(super) struct EdgeColumn<'a> {
    pub start: i32,
    pub end: i32,
    pub spans: &'a [Span],
    /// The neighbour is planned but not drawn yet: its terrain is not known
    /// to be empty, so the sides facing it are left out, not drawn as walls.
    pub unknown: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tint {
    None,
    Grass,
    Foliage,
    Dry,
    Water,
    Constant(u32),
}
#[derive(Clone, Copy)]
struct Style {
    layer: u16,
    tint: Tint,
    translucent: bool,
}
#[derive(Clone, Copy)]
struct Styles {
    leaves: bool,
    faces: [Option<Style>; 2],
    fluid: u8,
    water_inset: u8,
    opaque: bool,
}
#[derive(Clone, Copy)]
struct Paint<L> {
    layer: u16,
    light: u16,
    color: u32,
    translucent: bool,
    /// The quad's look (`Look`): its `QuadLook`'s words while the pack reads them
    /// (`Mesher::looks`), else nothing.
    look: L,
}
/// Render the outer shell at two blocks per cell. Finer cells also
/// retain the layers visible through holes when culling is off.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Leaf {
    None,
    Opaque,
    Shell,
    Layers,
}
impl Leaf {
    fn cutout(self) -> bool {
        matches!(self, Self::Shell | Self::Layers)
    }
}
// Keep the three independent flags in the byte beside the leaf and fluid
// fields. Emissive blocks can cast shadows without receiving them.
#[derive(Clone, Copy)]
struct Occlusion(u8);
impl Occlusion {
    fn new(opaque: bool) -> Self {
        Self(u8::from(opaque))
    }

    fn with_shading(self, casts: bool, receives: bool) -> Self {
        Self((self.0 & 1) | (u8::from(casts) << 1) | (u8::from(receives) << 2))
    }

    fn opaque(self) -> bool {
        self.0 & 1 != 0
    }

    fn casts(self) -> bool {
        self.0 & 2 != 0
    }

    fn receives(self) -> bool {
        self.0 & 4 != 0
    }
}
#[derive(Clone, Copy)]
struct Material<L> {
    occlusion: Occlusion,
    leaf: Leaf,
    faces: [Option<Paint<L>>; 2],
    fluid: u8,
    water_inset: u8,
}
/// What a far face carries of its quad's look, chosen once per tile: nothing (`()`) where tiles
/// carry no looks, so the paints, materials and segments a tile keeps and the key its faces
/// merge by have their sizes before looks; the `QuadLook`'s words (`[u32; 2]`) where they do.
trait Look: Copy + Ord {
    fn make(look: impl FnOnce() -> [u32; 2]) -> Self;
    fn words(self) -> [u32; 2];
}
impl Look for () {
    fn make(_: impl FnOnce() -> [u32; 2]) -> Self {}
    fn words(self) -> [u32; 2] {
        [0; 2]
    }
}
impl Look for [u32; 2] {
    fn make(look: impl FnOnce() -> [u32; 2]) -> Self {
        look()
    }
    fn words(self) -> [u32; 2] {
        self
    }
}
/// A clipped band borders a live writer. There is no evidence of an air
/// block across the cut, so do not add a cap or lower a fluid surface there.
#[derive(Default, Clone, Copy)]
pub(super) struct CutPlanes {
    pub(super) bottom: Option<i16>,
    pub(super) top: Option<i16>,
}

#[derive(Default)]
pub(super) struct Mesher {
    pub(super) window: Option<CutPlanes>,
    styles: FxHashMap<(BlockStateId, u8), Styles>,
    /// Whether quads get their looks (`crate::mesher::QuadLook`), as the section mesher's
    /// `looks`: 0 not, 1 with the Overworld's face shades, 2 with the Nether's.
    pub(super) looks: u8,
    /// A `shaders/` pack draws the terrain: the vertex alpha as the section mesher's
    /// `shader_pack` gives it (`crate::mesher::for_shaders_format`).
    pub(super) shader_pack: bool,
    pub(super) leaf_faces: u8,
    pub(super) smooth_lighting: bool,
    pub(super) biome_blend: u8,
}
pub(super) fn fluid_kind(name: &str) -> u8 {
    match name {
        "minecraft:water" | "minecraft:bubble_column" => 1,
        "minecraft:lava" => 2,
        _ => 0,
    }
}

impl Mesher {
    pub(super) fn leaf_mode(&self, level: u8) -> Leaf {
        match (self.leaf_faces, level) {
            (2, 0) => Leaf::Layers,
            (1 | 2, 0 | 1) => Leaf::Shell,
            _ => Leaf::Opaque,
        }
    }
    pub(super) fn new(vertical_window: bool) -> Self {
        Self {
            window: vertical_window.then(CutPlanes::default),
            ..Self::default()
        }
    }
    pub(super) fn mesh(
        &mut self,
        key: TileKey,
        columns: &[&[Span]],
        covered: &FxHashSet<(i32, i32)>,
        covered_bounds: Option<[i32; 4]>,
        context: &WorkerContext,
        neighbors: &[Vec<EdgeColumn<'_>>; 4],
        finer: &[TileKey],
    ) -> SectionMesh {
        self.mesh_with_parts(
            key,
            columns,
            covered,
            covered_bounds,
            context,
            neighbors,
            finer,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn mesh_with_parts(
        &mut self,
        key: TileKey,
        columns: &[&[Span]],
        covered: &FxHashSet<(i32, i32)>,
        covered_bounds: Option<[i32; 4]>,
        context: &WorkerContext,
        neighbors: &[Vec<EdgeColumn<'_>>; 4],
        finer: &[TileKey],
        previous: Option<&Previous>,
    ) -> SectionMesh {
        let (c, b) = (covered, covered_bounds);
        let vertical = self.window;
        let leaves = self.leaf_mode(key.level);
        let mut tints = TileTints::new(key, columns, neighbors, self.biome_blend);
        match self.looks != 0 {
            false => {
                let material =
                    |s: &Span, d, at| self.material(s, d, at, context, leaves, &mut tints);
                mesh_tile::<()>(
                    key,
                    columns,
                    c,
                    b,
                    neighbors,
                    finer,
                    vertical,
                    previous.map(|p| (p, context)),
                    material,
                )
            }
            true => {
                let material =
                    |s: &Span, d, at| self.material(s, d, at, context, leaves, &mut tints);
                mesh_tile::<[u32; 2]>(
                    key, columns, c, b, neighbors, finer, vertical, None, material,
                )
            }
        }
    }
    /// `at`: the block column the face covers, for the grass colours that
    /// change across a biome (swamps).
    fn material<L: Look>(
        &mut self,
        span: &Span,
        direction: Direction,
        at: [i32; 2],
        context: &WorkerContext,
        leaves: Leaf,
        tints: &mut TileTints<'_>,
    ) -> Material<L> {
        let styles = *self
            .styles
            .entry((span.state, direction as u8))
            .or_insert_with(|| {
                let assets = &context.assets;
                let state = assets.registry.state(span.state);
                let name = state.map_or("", |s| s.name.as_str());
                let fluid = fluid_kind(name);
                if fluid != 0 {
                    let sprite = match (fluid, direction) {
                        (1, Direction::Up | Direction::Down) => "block/water_still",
                        (1, _) => "block/water_flow",
                        _ => "block/lava_still",
                    };
                    let render = &context.render;
                    let layer = render
                        .sprite_layers
                        .get(sprite)
                        .or_else(|| render.sprite_layers.get(&format!("minecraft:{sprite}")))
                        .copied()
                        .unwrap_or(0) as u16;
                    return Styles {
                        leaves: false,
                        faces: [
                            Some(Style {
                                layer,
                                tint: if fluid == 1 { Tint::Water } else { Tint::None },
                                translucent: fluid == 1,
                            }),
                            None,
                        ],
                        fluid,
                        // Full and falling water both hold eight ninths
                        // of a block. Thin streams can hold as little as one.
                        water_inset: if name == "minecraft:water" {
                            state
                                .and_then(|state| {
                                    horizon_world::fluid::FluidState::from_block(state).ok()
                                })
                                .map_or(0, |water| 8 - water.amount())
                        } else {
                            0
                        },
                        opaque: fluid == 2,
                    };
                }
                let leaves = name.ends_with("_leaves");
                let tint = match name.strip_prefix("minecraft:").unwrap_or(name) {
                    "spruce_leaves" => Tint::Constant(0x61_9961),
                    "birch_leaves" => Tint::Constant(0x80_A755),
                    // Cherry (and other pre-coloured) leaves: the texture is
                    // already pink; biome foliage tint turns a grove yellow (#4688).
                    "cherry_leaves"
                    | "azalea_leaves"
                    | "flowering_azalea_leaves"
                    | "pale_oak_leaves" => Tint::None,
                    "leaf_litter" => Tint::Dry,
                    _ if leaves => Tint::Foliage,
                    _ => Tint::Grass,
                };
                let models = context
                    .render
                    .model_catalog
                    .collect(span.state, BlockPos::new(0, 0, 0))
                    .ok();
                let opaque = leaves
                    || models
                        .iter()
                        .flatten()
                        .flat_map(|(_, model)| &model.faces)
                        .any(|face| !face.translucent);
                let mut matching = models
                    .iter()
                    .flatten()
                    .flat_map(|(_, model)| &model.faces)
                    .filter(|face| face.quad.facing == direction);
                let mut faces = [None; 2];
                for slot in &mut faces {
                    let Some(face) = matching.next() else { break };
                    *slot = Some(Style {
                        // Cache the sprite separately from the choice of leaf
                        // detail, which can change between tiles on a worker.
                        layer: face.layer as u16 | if face.opaque { OPAQUE_LAYER } else { 0 },
                        tint: if face.quad.tint_index >= 0 {
                            tint
                        } else {
                            Tint::None
                        },
                        translucent: face.translucent && !leaves,
                    });
                    // Grass's tinted side overlay must follow its untinted base.
                    if name != "minecraft:grass_block"
                        || matches!(direction, Direction::Up | Direction::Down)
                    {
                        break;
                    }
                }
                Styles {
                    leaves,
                    opaque,
                    faces,
                    fluid,
                    water_inset: 0,
                }
            });
        let looks = self.looks;
        let fluid = styles.fluid != 0;
        let shade = match direction {
            Direction::Up => 1.0,
            Direction::Down => 0.5,
            Direction::North | Direction::South => 0.8,
            Direction::West | Direction::East => 0.6,
        };
        let leaf = if styles.leaves { leaves } else { Leaf::None };
        let facts = context.tables.facts(span.state);
        let casts = self.smooth_lighting
            && !self.shader_pack
            && looks == 0
            && !fluid
            && !styles.leaves
            && facts.is_some_and(|f| f.shade <= 0.2);
        Material {
            occlusion: Occlusion::new(styles.opaque)
                .with_shading(casts, casts && facts.is_some_and(|f| f.emission == 0)),
            leaf,
            faces: styles.faces.map(|face| {
                face.map(|face| {
                    let rgb = match face.tint {
                        Tint::None => 0xffffff,
                        Tint::Constant(color) => color,
                        tint => tints.resolve(tint, span, at, &context.biomes),
                    };
                    let level = facts.map_or(0, |f| f.emission);
                    let color = far_color(
                        rgb,
                        shade,
                        (context.tables.hdr_tier(span.state), level),
                        fluid.then_some(direction),
                        self.shader_pack,
                    );
                    Paint {
                        look: L::make(|| far_look(looks, rgb, direction, fluid)),
                        layer: face.layer
                            | if leaf == Leaf::Opaque {
                                OPAQUE_LAYER
                            } else {
                                0
                            },
                        light: span.light,
                        color,
                        translucent: face.translucent,
                    }
                })
            }),
            fluid: styles.fluid,
            water_inset: styles.water_inset,
        }
    }
}

/// A far face's vertex colour: tint 0xRRGGBB times `shade`, with its block's HDR tier and light
/// level (`light`, from `MeshTables::hdr_tier` and the block's emission) as the section mesher
/// writes them, so a light source keeps shining across the LOD boundary; and the same fluid flag
/// on a `fluid` face, so the material stage's water reaches the distant tiles too. A
/// `shader_pack` takes the `shaders/` format (`crate::mesher::for_shaders_format`).
fn far_color(
    rgb: u32,
    shade: f32,
    light: (u8, u8),
    fluid: Option<Direction>,
    shader_pack: bool,
) -> u32 {
    // The colour keeps the Overworld's shades in every dimension; a shader pack's `shade` is the
    // dimension's.
    let channel = |shift: u32| (((rgb >> shift) & 255u32) as f32 * shade) as u32;
    let color = crate::mesher::giving_off(
        crate::mesher::emitting(
            channel(16) | channel(8) << 8 | channel(0) << 16 | 0xff000000,
            light.0,
        ),
        light.1,
    );
    if shader_pack {
        crate::mesher::for_shaders_format(color, fluid.map(|d| d as usize))
    } else if fluid.is_some() {
        as_fluid(color)
    } else {
        color
    }
}

/// The top vertex of a far tile of one block whose HDR tier and light level are `light`, on
/// sprite `layer`, as the LOD mesher emits it for a pack that isn't `shaders/`.
#[cfg(test)]
pub(crate) fn far_top_vertex(light: (u8, u8), layer: u16) -> TerrainVertex {
    let span = Span {
        min: 0,
        max: 4,
        state: BlockStateId(1),
        biome: 0,
        light: 240,
    };
    let columns: Vec<[Span; 1]> = vec![[span]; CELLS * CELLS];
    let refs: Vec<&[Span]> = columns.iter().map(|s| s.as_slice()).collect();
    let key = TileKey {
        x: 0,
        z: 0,
        level: 0,
    };
    let paint = |s: &Span, _, _| Material::<()> {
        faces: [
            Some(Paint {
                layer,
                light: s.light,
                color: far_color(0xffffff, 1.0, light, None, false),
                translucent: false,
                look: (),
            }),
            None,
        ],
        fluid: 0,
        water_inset: 0,
        occlusion: Occlusion::new(true),
        leaf: Leaf::None,
    };
    let (no_edges, covered) = (Default::default(), FxHashSet::default());
    let mesh = mesh_columns_with_edges(key, &refs, &covered, None, &no_edges, &[], paint);
    let top = mesh.solid.iter().map(|v| v.pos[1]).fold(f32::MIN, f32::max);
    let quads = mesh.solid.as_chunks::<4>().0;
    quads
        .iter()
        .find(|q| q.iter().all(|v| v.pos[1] == top))
        .unwrap()[0]
}

/// A far face's `QuadLook` words (`Mesher::looks`: 0 none, 1 the Overworld's shades, 2 the
/// Nether's) for its tint 0xRRGGBB: no ambient occlusion. A `fluid`'s side has the top's shade
/// times the side's, as the section mesher gives it.
pub(crate) fn far_look(looks: u8, rgb: u32, direction: Direction, fluid: bool) -> [u32; 2] {
    if looks == 0 {
        return [0; 2];
    }
    let nether = looks == 2;
    let mut shade = crate::mesher::cardinal_shade(nether, direction);
    if fluid && !matches!(direction, Direction::Up | Direction::Down) {
        shade *= crate::mesher::cardinal_shade(nether, Direction::Up);
    }
    crate::mesher::QuadLook::new(rgb, shade, direction as u32, [1.0; 4]).0
}

struct Segment<'a, L> {
    span: &'a Span,
    min: f32,
    max: f32,
    material: Material<L>,
    top: bool,
    bottom: bool,
}
impl<L> Segment<'_, L> {
    /// Never expand an arbitrarily tall custom column into individual quads.
    fn interior_caps(&self) -> bool {
        self.material.leaf == Leaf::Layers && (2.0..=32.0).contains(&(self.max - self.min))
    }
}
fn hides<L>(
    neighbor: &Span,
    material: Material<L>,
    current: &Span,
    current_material: Material<L>,
) -> bool {
    if current_material.leaf == Leaf::Layers && material.leaf.cutout() {
        return false;
    }
    (material.occlusion.opaque() && (!material.leaf.cutout() || current_material.leaf.cutout()))
        || neighbor.state == current.state
        || (material.fluid != 0 && material.fluid == current_material.fluid)
}

/// Still one byte in the face key. Water walls use a half-scale
/// flow sprite and the caps use a different axis from other terrain.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FaceUv {
    Normal,
    Mirror,
    Water,
    WaterBothSides,
}

/// What faces merge by. The colour's alpha holds the HDR class and the block's light level
/// (`mesher::giving_off`), which a pack's `emission` reads, so faces of other levels stay apart.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FaceKey {
    direction: Direction,
    plane: u32,
    overlay: u8,
    layer: u16,
    light: u16,
    color: u32,
    translucent: bool,
    uv: FaceUv,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
}
/// Faces by what they merge by: their key and their look (`Look`).
type FaceOrder = (u64, u64);
type Faces<L> = Vec<((FaceOrder, L), Rect)>;
impl FaceKey {
    // Store the fields in comparison order, so equal planes can
    // be grouped with two word comparisons and no per-group allocation.
    fn order(self) -> FaceOrder {
        debug_assert!(self.overlay < 16 && (self.direction as u8) < 16);
        let hi = (self.direction as u64) << 52
            | u64::from(self.plane) << 20
            | u64::from(self.overlay) << 16
            | u64::from(self.layer);
        let lo = u64::from(self.light) << 40
            | u64::from(self.color) << 8
            | u64::from(self.translucent) << 2
            | self.uv as u64;
        (hi, lo)
    }
    fn from_order((hi, lo): FaceOrder) -> Self {
        Self {
            direction: Direction::ALL[((hi >> 52) & 15) as usize],
            plane: (hi >> 20) as u32,
            overlay: ((hi >> 16) & 15) as u8,
            layer: hi as u16,
            light: (lo >> 40) as u16,
            color: (lo >> 8) as u32,
            translucent: lo & 4 != 0,
            uv: [
                FaceUv::Normal,
                FaceUv::Mirror,
                FaceUv::Water,
                FaceUv::WaterBothSides,
            ][(lo & 3) as usize],
        }
    }
}
fn add_face<L: Look>(
    faces: &mut Faces<L>,
    direction: Direction,
    plane: f32,
    rect: Rect,
    material: Material<L>,
) {
    for (overlay, paint) in material.faces.into_iter().enumerate() {
        let Some(paint) = paint else { continue };
        let key = FaceKey {
            direction,
            plane: plane.to_bits(),
            overlay: overlay as u8,
            layer: paint.layer,
            light: paint.light,
            color: paint.color,
            translucent: paint.translucent,
            uv: if material.fluid == 1 {
                FaceUv::Water
            } else if material.leaf != Leaf::None
                && matches!(
                    direction,
                    Direction::Up | Direction::North | Direction::East
                )
            {
                FaceUv::Mirror
            } else {
                FaceUv::Normal
            },
        };
        faces.push(((key.order(), paint.look), rect));
    }
}

#[cfg(test)]
fn mesh_columns(
    key: TileKey,
    columns: &[Column],
    covered: &FxHashSet<(i32, i32)>,
    covered_bounds: Option<[i32; 4]>,
    material: impl FnMut(&Span, Direction, [i32; 2]) -> Material<()>,
) -> SectionMesh {
    mesh_columns_with_neighbors(key, columns, covered, covered_bounds, &[], material)
}
#[cfg(test)]
fn mesh_columns_with_neighbors(
    key: TileKey,
    columns: &[Column],
    covered: &FxHashSet<(i32, i32)>,
    covered_bounds: Option<[i32; 4]>,
    neighbors: &[Column],
    material: impl FnMut(&Span, Direction, [i32; 2]) -> Material<()>,
) -> SectionMesh {
    assert!(neighbors.is_empty() || neighbors.len() == 4 * CELLS);
    let stride = key.size() / CELLS as i32;
    let columns: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
    let edges = std::array::from_fn(|side| {
        neighbors
            .get(side * CELLS..(side + 1) * CELLS)
            .unwrap_or(&[])
            .iter()
            .enumerate()
            .map(|(row, column)| EdgeColumn {
                start: row as i32 * stride,
                end: (row as i32 + 1) * stride,
                spans: column.spans.as_slice(),
                unknown: false,
            })
            .collect()
    });
    mesh_columns_with_edges::<()>(
        key,
        &columns,
        covered,
        covered_bounds,
        &edges,
        &[],
        material,
    )
}
/// From this tile level up a cell is 64 blocks wide or more: the strata
/// inside the ground cannot be told apart, so a column is its surface.
const HEIGHTMAP_LEVEL: u8 = 6;
/// `column` as a heightmap: its top solid span reaching down to the bottom of
/// the world (so the walls toward lower neighbours are one face of the
/// surface's material, merged along the cliff), and the fluid over it.
fn heightmap(column: &[Span], mut fluid: impl FnMut(&Span) -> bool) -> Spans {
    let Some((top, below)) = column.split_last() else {
        return Spans::new();
    };
    let ground = |span: &Span| Span {
        min: crate::chunk::MIN_Y as i16,
        ..*span
    };
    let mut spans = Spans::with_capacity(2);
    if !fluid(top) {
        spans.push(ground(top));
    } else if let Some(under) = below.iter().rev().find(|&span| !fluid(span)) {
        // The bed is under all of the water, however many spans the water
        // takes: a chunk's own columns shade it a span a light level, a
        // previewed far column one span for the run.
        spans.push(ground(under));
        spans.push(Span {
            min: under.max,
            ..*top
        });
    } else {
        spans.push(*top);
    }
    spans
}
#[cfg(test)]
fn mesh_columns_with_edges<L: Look>(
    key: TileKey,
    columns: &[&[Span]],
    covered: &FxHashSet<(i32, i32)>,
    covered_bounds: Option<[i32; 4]>,
    neighbors: &[Vec<EdgeColumn<'_>>; 4],
    finer: &[TileKey],
    material: impl FnMut(&Span, Direction, [i32; 2]) -> Material<L>,
) -> SectionMesh {
    mesh_tile(
        key,
        columns,
        covered,
        covered_bounds,
        neighbors,
        finer,
        None,
        None,
        material,
    )
}
#[allow(clippy::too_many_arguments)]
fn mesh_tile<L: Look>(
    key: TileKey,
    columns: &[&[Span]],
    covered: &FxHashSet<(i32, i32)>,
    covered_bounds: Option<[i32; 4]>,
    neighbors: &[Vec<EdgeColumn<'_>>; 4],
    finer: &[TileKey],
    window: Option<CutPlanes>,
    reuse: Option<(&Previous, &WorkerContext)>,
    mut material: impl FnMut(&Span, Direction, [i32; 2]) -> Material<L>,
) -> SectionMesh {
    assert_eq!(columns.len(), CELLS * CELLS);
    // The heightmap columns are built here and borrowed like the tile's own.
    let heightmap_columns: Vec<Spans>;
    let heightmap_refs: Vec<&[Span]>;
    let heightmap_edges: [Vec<Spans>; 4];
    let heightmap_neighbors: [Vec<EdgeColumn<'_>>; 4];
    let (columns, neighbors) = if window.is_none() && key.level >= HEIGHTMAP_LEVEL {
        let [ox, _, oz] = key.origin();
        let mut fluid = |span: &Span| material(span, Direction::Up, [ox - 1, oz]).fluid != 0;
        heightmap_columns = columns
            .iter()
            .map(|column| heightmap(column, &mut fluid))
            .collect();
        heightmap_edges = neighbors.each_ref().map(|side| {
            side.iter()
                .map(|edge| heightmap(edge.spans, &mut fluid))
                .collect()
        });
        heightmap_refs = heightmap_columns.iter().map(Spans::as_slice).collect();
        heightmap_neighbors = std::array::from_fn(|side| {
            neighbors[side]
                .iter()
                .zip(&heightmap_edges[side])
                .map(|(edge, spans)| EdgeColumn {
                    start: edge.start,
                    end: edge.end,
                    spans: spans.as_slice(),
                    unknown: edge.unknown,
                })
                .collect()
        });
        (&heightmap_refs[..], &heightmap_neighbors)
    } else {
        (columns, neighbors)
    };
    let mut count = CELLS * CELLS;
    let edge_offsets = std::array::from_fn::<_, 4, _>(|side| {
        let start = count;
        count += neighbors[side].len();
        start
    });
    let stride = key.size() / CELLS as i32;
    let [ox, _, oz] = key.origin();
    // A cell meets full-detail or finer terrain: it is meshed in smaller steps.
    let cell_step = |x: usize, z: usize| {
        let (wx, wz) = (ox + x as i32 * stride, oz + z as i32 * stride);
        let overlaps = covered_bounds.is_some_and(|[x0, z0, x1, z1]| {
            wx < x1 && wx + stride > x0 && wz < z1 && wz + stride > z0
        });
        let mut step = if overlaps { stride.min(16) } else { stride };
        for other in finer {
            let [x, _, z] = other.origin();
            if wx < x + other.size() && x < wx + stride && wz < z + other.size() && z < wz + stride
            {
                step = step.min(other.size());
            }
        }
        // The cells of the coarsest tiles are thousands of blocks wide: a
        // few steps each keep the work bounded, the cut around finer terrain
        // coarse for as long as such a tile stands in for its children.
        step.max(stride / MAX_STEPS)
    };
    let finer_keys: FxHashSet<_> = finer.iter().copied().collect();
    let mut finer_levels: Vec<_> = finer.iter().map(|key| key.level).collect();
    finer_levels.sort_unstable();
    finer_levels.dedup();
    let is_covered = |x: i32, z: i32| {
        covered.contains(&(x.div_euclid(16), z.div_euclid(16)))
            || finer_levels.iter().any(|&level| {
                let size = 16 << level;
                finer_keys.contains(&TileKey {
                    x: x.div_euclid(size),
                    z: z.div_euclid(size),
                    level,
                })
            })
    };
    // A full cell can still be replaced wholesale by a near chunk or a
    // finer tile. Never use its old column as a wall around visible air.
    // Across a tile boundary the seal has no sampled neighbour either.
    let near = !covered.is_empty()
        && covered_bounds.is_none_or(|[x0, z0, x1, z1]| {
            ox <= x1 && ox + key.size() >= x0 && oz <= z1 && oz + key.size() >= z0
        });
    let has_cut = window.is_some() && (near || !finer.is_empty());
    let whole = |x: usize, z: usize| {
        if cell_step(x, z) != stride {
            return false;
        }
        if !has_cut {
            return true;
        }
        let (wx, wz) = (ox + x as i32 * stride, oz + z as i32 * stride);
        !(is_covered(wx, wz)
            || (x == 0 && is_covered(wx - 1, wz))
            || (x + 1 == CELLS && is_covered(wx + stride, wz))
            || (z == 0 && is_covered(wx, wz - 1))
            || (z + 1 == CELLS && is_covered(wx, wz + stride)))
    };
    let filled = fill_buried_gaps(
        columns,
        neighbors,
        stride,
        window.is_some(),
        whole,
        |span| material(span, Direction::Up, [ox - 1, oz]),
    );
    // A cell's faces take the colours at its centre. The tile's neighbours'
    // columns only hide faces, so their colours never show.
    let centre = |i: usize| {
        if i < CELLS * CELLS {
            [
                ox + (i % CELLS) as i32 * stride + stride / 2,
                oz + (i / CELLS) as i32 * stride + stride / 2,
            ]
        } else {
            [ox - 1, oz]
        }
    };
    let cuts = window.unwrap_or_default();
    let mut materials = Vec::new();
    let prepared: Vec<Vec<Segment<'_, L>>> = filled
        .iter()
        .map(FilledSpans::as_slice)
        .chain(neighbors.iter().flatten().map(|edge| edge.spans))
        .enumerate()
        .map(|(index, column)| {
            let at = centre(index);
            materials.clear();
            materials.extend(column.iter().map(|s| material(s, Direction::Up, at)));
            column
                .iter()
                .enumerate()
                .filter(|(_, span)| span.min < span.max)
                .map(|(i, span)| {
                    let current = materials[i];
                    let top = cuts.top != Some(span.max)
                        && !column.get(i + 1).is_some_and(|next| {
                            next.min == span.max && hides(next, materials[i + 1], span, current)
                        });
                    let bottom = cuts.bottom != Some(span.min)
                        && (i == 0
                            || !(column[i - 1].max == span.min
                                && hides(&column[i - 1], materials[i - 1], span, current)));
                    Segment {
                        span,
                        min: f32::from(span.min),
                        max: f32::from(span.max)
                            - if current.fluid == 1 && top {
                                // Only real exposed tops get FluidRenderer's
                                // epsilon. A writer cut retains the full span.
                                (1. + f32::from(current.water_inset)) / 9. + 0.001
                            } else if current.fluid != 0 && top {
                                1.0 / 9.0
                            } else {
                                0.0
                            },
                        material: current,
                        top,
                        bottom,
                    }
                })
                .collect()
        })
        .collect();
    // Only split tiles whose faces use normal tiled UVs. At very
    // large strides a wall can instead use scaled texture coordinates.
    let parts = reuse
        .filter(|_| key.size() <= MAX_FACE as i32)
        .map(|(cache, context)| parts::Parts::prepare(key, cache, context, &prepared, neighbors));
    let skip = parts.as_ref().filter(|parts| parts.any());
    let mut faces = Faces::<L>::new();
    for z in 0..CELLS {
        for x in 0..CELLS {
            let (wx, wz) = (ox + x as i32 * stride, oz + z as i32 * stride);
            let step = cell_step(x, z);
            let column = &prepared[z * CELLS + x];
            let own_sky = column.last().map_or(0, |top| top.span.light & 0xff);
            for dz in (0..stride).step_by(step as usize) {
                for dx in (0..stride).step_by(step as usize) {
                    if is_covered(wx + dx, wz + dz) {
                        continue;
                    }
                    let (x0, z0) = (
                        (x as i32 * stride + dx) as f32,
                        (z as i32 * stride + dz) as f32,
                    );
                    let (x1, z1) = (x0 + step as f32, z0 + step as f32);
                    for segment in column {
                        if skip.is_some_and(|p| p.includes(segment.span.min, segment.span.max)) {
                            continue;
                        }
                        // Only the planes strictly inside the sampled span.
                        // Neither cut of a vertical window is a new leaf cap.
                        if segment.interior_caps() {
                            let rect = Rect {
                                u0: x0,
                                u1: x1,
                                v0: z0,
                                v1: z1,
                            };
                            let down =
                                material(segment.span, Direction::Down, centre(z * CELLS + x));
                            for plane in
                                i32::from(segment.span.min) + 1..i32::from(segment.span.max)
                            {
                                add_face(
                                    &mut faces,
                                    Direction::Up,
                                    plane as f32,
                                    rect,
                                    segment.material,
                                );
                                add_face(&mut faces, Direction::Down, plane as f32, rect, down);
                            }
                        }
                        if segment.top {
                            let mut cap = segment.material;
                            if cap.occlusion.receives() && key.level <= 1 {
                                // The first block above this cap belongs to the same
                                // reuse band as the cap. No extra slab dependency.
                                let y = segment.span.max;
                                let blocks = |i: usize| {
                                    prepared[i].iter().rev().any(|s| {
                                        s.span.min <= y
                                            && s.span.max > y
                                            && s.material.occlusion.casts()
                                    })
                                };
                                let edge = |side: usize, along: usize| {
                                    let at = along as i32 * stride + stride / 2;
                                    neighbors[side].iter().enumerate().any(|(n, col)| {
                                        !col.unknown
                                            && col.start <= at
                                            && at < col.end
                                            && blocks(edge_offsets[side] + n)
                                    })
                                };
                                let i = z * CELLS + x;
                                let count = [
                                    if x == 0 { edge(0, z) } else { blocks(i - 1) },
                                    if x + 1 == CELLS {
                                        edge(1, z)
                                    } else {
                                        blocks(i + 1)
                                    },
                                    if z == 0 {
                                        edge(2, x)
                                    } else {
                                        blocks(i - CELLS)
                                    },
                                    if z + 1 == CELLS {
                                        edge(3, x)
                                    } else {
                                        blocks(i + CELLS)
                                    },
                                ]
                                .into_iter()
                                .map(u32::from)
                                .sum::<u32>();
                                // Each cardinal neighbour shades two corners by
                                // 20%. Average them in the packed solid colour.
                                if count != 0 {
                                    for paint in cap.faces.iter_mut().flatten() {
                                        let channel = |s: u32| {
                                            ((((paint.color >> s) & 255) * (10 - count) + 5) / 10)
                                                << s
                                        };
                                        paint.color = (paint.color & 0xff00_0000)
                                            | channel(0)
                                            | channel(8)
                                            | channel(16);
                                    }
                                }
                            }
                            add_face(
                                &mut faces,
                                Direction::Up,
                                segment.max,
                                Rect {
                                    u0: x0,
                                    v0: z0,
                                    u1: x1,
                                    v1: z1,
                                },
                                cap,
                            );
                        }
                        if segment.bottom {
                            add_face(
                                &mut faces,
                                Direction::Down,
                                segment.min,
                                Rect {
                                    u0: x0,
                                    v0: z0,
                                    u1: x1,
                                    v1: z1,
                                },
                                material(segment.span, Direction::Down, centre(z * CELLS + x)),
                            );
                        }
                        for (direction, nx, nz, edge, nw, plane, u0, u1) in [
                            (
                                Direction::West,
                                x as i32 - 1,
                                z as i32,
                                dx == 0,
                                [wx + dx - 1, wz + dz],
                                x0,
                                z0,
                                z1,
                            ),
                            (
                                Direction::East,
                                x as i32 + 1,
                                z as i32,
                                dx + step == stride,
                                [wx + dx + step, wz + dz],
                                x1,
                                z0,
                                z1,
                            ),
                            (
                                Direction::North,
                                x as i32,
                                z as i32 - 1,
                                dz == 0,
                                [wx + dx, wz + dz - 1],
                                z0,
                                x0,
                                x1,
                            ),
                            (
                                Direction::South,
                                x as i32,
                                z as i32 + 1,
                                dz + step == stride,
                                [wx + dx, wz + dz + step],
                                z1,
                                x0,
                                x1,
                            ),
                        ] {
                            // Near meshes may have culled against the real neighbor.
                            // Keep a finite seal where their full-detail area begins:
                            // opaque only, as the near water carries on into the far
                            // water and a seal shows through it as a wall.
                            if is_covered(nw[0], nw[1]) {
                                if segment.material.occlusion.opaque() {
                                    // A seal has no sampled neighbor to lend it sky.
                                    // Using the island cap lights up its entire keel.
                                    let seal_sky = if window.is_some() {
                                        segment.span.light & 0xff
                                    } else {
                                        own_sky
                                    };
                                    add_side(
                                        &mut faces,
                                        direction,
                                        plane,
                                        u0,
                                        u1,
                                        segment,
                                        &[],
                                        || material(segment.span, direction, centre(z * CELLS + x)),
                                        seal_sky,
                                    );
                                }
                            } else if !edge {
                                add_side(
                                    &mut faces,
                                    direction,
                                    plane,
                                    u0,
                                    u1,
                                    segment,
                                    column,
                                    || material(segment.span, direction, centre(z * CELLS + x)),
                                    own_sky,
                                );
                            } else if (0..CELLS as i32).contains(&nx)
                                && (0..CELLS as i32).contains(&nz)
                            {
                                add_side(
                                    &mut faces,
                                    direction,
                                    plane,
                                    u0,
                                    u1,
                                    segment,
                                    &prepared[nz as usize * CELLS + nx as usize],
                                    || material(segment.span, direction, centre(z * CELLS + x)),
                                    own_sky,
                                );
                            } else {
                                let edge_side = match direction {
                                    Direction::West => 0,
                                    Direction::East => 1,
                                    Direction::North => 2,
                                    Direction::South => 3,
                                    _ => unreachable!(),
                                };
                                if neighbors[edge_side].is_empty() {
                                    add_side(
                                        &mut faces,
                                        direction,
                                        plane,
                                        u0,
                                        u1,
                                        segment,
                                        &[],
                                        || material(segment.span, direction, centre(z * CELLS + x)),
                                        own_sky,
                                    );
                                }
                                // A coarse face can meet several finer columns.
                                // Clip each interval independently to avoid missing walls.
                                for (i, edge) in neighbors[edge_side].iter().enumerate() {
                                    if edge.unknown {
                                        continue;
                                    }
                                    let start = u0.max(edge.start as f32);
                                    let end = u1.min(edge.end as f32);
                                    if start < end {
                                        add_side(
                                            &mut faces,
                                            direction,
                                            plane,
                                            start,
                                            end,
                                            segment,
                                            &prepared[edge_offsets[edge_side] + i],
                                            || {
                                                material(
                                                    segment.span,
                                                    direction,
                                                    centre(z * CELLS + x),
                                                )
                                            },
                                            own_sky,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let mut mesh = SectionMesh::default();
    // Keep the exact key and encounter order. Reuse the same plane
    // scratch allocation through every cut, including single tall walls.
    faces.sort_by_key(|&(key, _)| key);
    let mut rects = Vec::new();
    let mut alternate = Vec::new();
    for group in faces.chunk_by(|a, b| a.0 == b.0) {
        let ((order, look), first) = group[0];
        let mut face = FaceKey::from_order(order);
        // Translucent terrain culls back faces. Only exposed water caps
        // and walls need both windings for the fine one- and two-block cells.
        if key.level <= 1 && face.uv == FaceUv::Water && face.direction != Direction::Down {
            face.uv = FaceUv::WaterBothSides;
        }
        let key = (face, look);
        if group.len() == 1 && parts.is_none() {
            emit(&mut mesh, key, first);
            continue;
        }
        rects.clear();
        rects.extend(group.iter().map(|&(_, rect)| rect));
        let grid = parts.as_ref().and_then(|p| p.partition(key.0, &mut rects));
        // Try both axes on the native 16x16 lattice, only within one
        // exact plane/material/light key. Leave sides, water, subcells
        // at cutouts and scaled UVs on the existing path.
        if !(window.is_some()
            && !key.0.translucent
            && matches!(key.0.direction, Direction::Up | Direction::Down)
            && stride <= MAX_FACE as i32 / CELLS as i32
            && rects.len() >= 4
            && merge_flat(&mut rects, &mut alternate, stride as f32))
        {
            merge(&mut rects, grid);
        }
        for &rect in &rects {
            emit(&mut mesh, key, rect)
        }
    }
    mesh.finish_sprite_layers();
    if let Some(parts) = parts {
        parts.finish(&mut mesh);
    }
    mesh
}

#[cfg(test)]
mod refinement_tests {
    use super::*;
    #[test]
    fn fallback_mesh_leaves_exactly_the_fine_tiles_footprints_empty() {
        let parent = TileKey {
            x: -1,
            z: -1,
            level: 5,
        };
        // Smaller than one coarse cell, away from the parent's outer edges.
        let fine = TileKey {
            x: -17,
            z: -17,
            level: 0,
        };
        let columns = vec![
            Column {
                surface: None,
                spans: vec![Span {
                    min: 0,
                    max: 8,
                    state: BlockStateId(1),
                    biome: 0,
                    light: 240,
                }]
                .into()
            };
            256
        ];
        let columns: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
        let mesh = mesh_columns_with_edges::<()>(
            parent,
            &columns,
            &FxHashSet::default(),
            None,
            &[Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            &[fine],
            |_, _, _| Material {
                faces: [
                    Some(Paint {
                        layer: 1,
                        light: 240,
                        color: u32::MAX,
                        translucent: false,
                        look: (),
                    }),
                    None,
                ],
                fluid: 0,
                water_inset: 0,
                occlusion: Occlusion::new(true),
                leaf: Leaf::None,
            },
        );
        let [ox, _, oz] = parent.origin();
        let [fx, _, fz] = fine.origin();
        let mut area = 0.0;
        for quad in mesh.solid.as_chunks::<4>().0 {
            if !quad.iter().all(|v| v.pos[1] == 8.0) {
                continue;
            }
            let a = glam::Vec3::from(quad[0].pos);
            let b = glam::Vec3::from(quad[1].pos);
            let c = glam::Vec3::from(quad[2].pos);
            let normal = (b - a).cross(c - a);
            area += normal.y;
            let min_x = quad.iter().map(|v| v.pos[0]).fold(f32::INFINITY, f32::min) + ox as f32;
            let max_x = quad
                .iter()
                .map(|v| v.pos[0])
                .fold(f32::NEG_INFINITY, f32::max)
                + ox as f32;
            let min_z = quad.iter().map(|v| v.pos[2]).fold(f32::INFINITY, f32::min) + oz as f32;
            let max_z = quad
                .iter()
                .map(|v| v.pos[2])
                .fold(f32::NEG_INFINITY, f32::max)
                + oz as f32;
            assert!(
                !(min_x < (fx + 16) as f32
                    && max_x > fx as f32
                    && min_z < (fz + 16) as f32
                    && max_z > fz as f32)
            );
        }
        assert_eq!(area, (parent.size() * parent.size() - 256) as f32);
    }
    /// A neighbour that is still to come draws no wall against it; an empty
    /// one (out of range) does.
    #[test]
    fn unknown_neighbor_leaves_its_side_out() {
        let key = TileKey {
            x: 0,
            z: 0,
            level: 0,
        };
        let columns = vec![
            Column {
                surface: None,
                spans: vec![Span {
                    min: 0,
                    max: 8,
                    state: BlockStateId(1),
                    biome: 0,
                    light: 240,
                }]
                .into()
            };
            256
        ];
        let columns: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
        let empty = Column::default();
        let east_quads = |unknown: bool| {
            let edge = EdgeColumn {
                start: 0,
                end: 16,
                spans: empty.spans.as_slice(),
                unknown,
            };
            let neighbors = [Vec::new(), vec![edge], Vec::new(), Vec::new()];
            let mesh = mesh_columns_with_edges::<()>(
                key,
                &columns,
                &FxHashSet::default(),
                None,
                &neighbors,
                &[],
                |_, _, _| Material {
                    faces: [
                        Some(Paint {
                            layer: 1,
                            light: 240,
                            color: u32::MAX,
                            translucent: false,
                            look: (),
                        }),
                        None,
                    ],
                    fluid: 0,
                    water_inset: 0,
                    occlusion: Occlusion::new(true),
                    leaf: Leaf::None,
                },
            );
            mesh.solid
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|quad| quad.iter().all(|v| v.pos[0] == 16.0))
                .count()
        };
        assert!(east_quads(false) > 0, "a wall faces the empty neighbour");
        assert_eq!(east_quads(true), 0, "none faces the unknown one");
    }
}

/// Result of [`fill_buried_gaps`]: borrows unchanged columns directly and
/// keeps changed short columns in inline [`Spans`] without per-column `Vec`
/// allocations.
enum FilledSpans<'a> {
    Borrowed(&'a [Span]),
    Owned(Spans),
}
impl FilledSpans<'_> {
    #[inline]
    fn as_slice(&self) -> &[Span] {
        match self {
            Self::Borrowed(spans) => spans,
            Self::Owned(spans) => spans.as_slice(),
        }
    }
}
/// The tile's columns with the gaps no open air reaches filled with the
/// material below them, or the fluid above them (kelp and seagrass leave gaps
/// in water): a cave seen from nowhere adds no faces. A gap is open when a
/// neighbouring column's top lies below the gap's top, so that column's open
/// air looks into it, when a gap of the tile's neighbour meets it, or when it
/// meets an open gap of a neighbouring column: the air under a canopy reaches
/// the sky through any clearing, where filling it raised pillars of the floor
/// block. Unknown neighbours, and cells that `whole` rejects (they meet
/// full-detail or finer terrain), count as open; those cells keep their gaps.
/// In vertical windows, air under a floating island can reach a gap too.
/// A liquid span there records real bounds, even inside a closed cavity.
fn fill_buried_gaps<'a, L>(
    columns: &'a [&'a [Span]],
    neighbors: &'a [Vec<EdgeColumn<'a>>; 4],
    stride: i32,
    vertical_window: bool,
    whole: impl Fn(usize, usize) -> bool,
    mut material: impl FnMut(&Span) -> Material<L>,
) -> Vec<FilledSpans<'a>> {
    let top = |spans: &[Span]| {
        spans
            .iter()
            .rev()
            .find(|span| span.min < span.max)
            .map_or(i16::MIN, |span| span.max)
    };
    // Each column's gaps: the index of the span above, the gap's bottom and top.
    let gaps_of = |spans: &[Span]| -> Vec<(usize, i16, i16)> {
        spans
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0].max < pair[1].min)
            .map(|(k, pair)| (k + 1, pair[0].max, pair[1].min))
            .collect()
    };
    let meets =
        |(lo, hi): (i16, i16), (other_lo, other_hi): (i16, i16)| lo < other_hi && other_lo < hi;
    let whole: [bool; CELLS * CELLS] = std::array::from_fn(|i| whole(i % CELLS, i / CELLS));
    let tops: [i16; CELLS * CELLS] =
        std::array::from_fn(|i| if whole[i] { top(columns[i]) } else { i16::MIN });
    let gaps: Vec<Vec<(usize, i16, i16)>> = (0..CELLS * CELLS)
        .map(|i| {
            if whole[i] {
                gaps_of(columns[i])
            } else {
                Vec::new()
            }
        })
        .collect();
    let touching = |side: usize, cell: usize| {
        let (start, end) = (cell as i32 * stride, (cell as i32 + 1) * stride);
        neighbors[side]
            .iter()
            .filter(move |edge| edge.start < end && start < edge.end)
    };
    let edge = |side: usize, cell: usize| {
        touching(side, cell)
            .map(|edge| top(edge.spans))
            .min()
            .unwrap_or(i16::MIN)
    };
    // A roof can extend past the floor. In that case the first span of
    // the next column starts above the gap's floor, leaving an opening.
    let open_below = |spans: &[Span], lo: i16| spans.first().is_some_and(|s| lo < s.min);
    // A gap across a tile edge may be open through tiles we cannot see.
    let edge_gap = |side: usize, cell: usize, gap: (i16, i16)| {
        touching(side, cell).any(|edge| {
            edge.unknown
                || (vertical_window && open_below(edge.spans, gap.0))
                || edge
                    .spans
                    .windows(2)
                    .any(|pair| pair[0].max < pair[1].min && meets((pair[0].max, pair[1].min), gap))
        })
    };
    let around = |i: usize| {
        let (x, z) = (i % CELLS, i / CELLS);
        [
            (x > 0).then(|| i - 1),
            (x + 1 < CELLS).then(|| i + 1),
            (z > 0).then(|| i - CELLS),
            (z + 1 < CELLS).then(|| i + CELLS),
        ]
        .into_iter()
        .flatten()
    };
    let mut open: Vec<Vec<bool>> = gaps.iter().map(|g| vec![false; g.len()]).collect();
    let mut reached = Vec::new();
    let mut flood = |open: &mut [Vec<bool>], i: usize, g: usize| {
        open[i][g] = true;
        reached.push((i, g));
        while let Some((i, g)) = reached.pop() {
            let (_, lo, hi) = gaps[i][g];
            for j in around(i) {
                for (h, &(_, other_lo, other_hi)) in gaps[j].iter().enumerate() {
                    if !open[j][h] && meets((lo, hi), (other_lo, other_hi)) {
                        open[j][h] = true;
                        reached.push((j, h));
                    }
                }
            }
        }
    };
    for i in 0..CELLS * CELLS {
        if open[i].iter().all(|&v| v) {
            continue;
        }
        let (x, z) = (i % CELLS, i / CELLS);
        let lowest = [
            if x > 0 { tops[i - 1] } else { edge(0, z) },
            if x + 1 < CELLS {
                tops[i + 1]
            } else {
                edge(1, z)
            },
            if z > 0 { tops[i - CELLS] } else { edge(2, x) },
            if z + 1 < CELLS {
                tops[i + CELLS]
            } else {
                edge(3, x)
            },
        ]
        .into_iter()
        .min()
        .unwrap_or(i16::MIN);
        for (g, &(_, lo, hi)) in gaps[i].iter().enumerate() {
            if open[i][g] {
                continue;
            }
            let gap = (lo, hi);
            if hi > lowest
                || (vertical_window && around(i).any(|j| open_below(columns[j], lo)))
                || (x == 0 && edge_gap(0, z, gap))
                || (x + 1 == CELLS && edge_gap(1, z, gap))
                || (z == 0 && edge_gap(2, x, gap))
                || (z + 1 == CELLS && edge_gap(3, x, gap))
            {
                flood(&mut open, i, g);
            }
        }
    }
    // Check materials only in cavities the open-air flood didn't reach.
    // Cutouts and water can reveal them. Maxless liquid spans must also
    // keep their real bounds instead of stretching to a floor or roof.
    if vertical_window || stride <= 2 {
        let mut visible = |span: &Span| {
            let m = material(span);
            m.leaf.cutout() || (vertical_window && m.fluid != 0)
        };
        for i in 0..CELLS * CELLS {
            let (x, z) = (i % CELLS, i / CELLS);
            for (g, &(above, lo, hi)) in gaps[i].iter().enumerate() {
                if open[i][g] {
                    continue;
                }
                if visible(&columns[i][above]) || visible(&columns[i][above - 1]) {
                    flood(&mut open, i, g);
                    continue;
                }
                let mut across = |column: &[Span]| {
                    column
                        .iter()
                        .any(|s| s.min < hi && lo < s.max && visible(s))
                };
                if around(i).any(|j| across(columns[j]))
                    || (x == 0 && touching(0, z).any(|e| across(e.spans)))
                    || (x + 1 == CELLS && touching(1, z).any(|e| across(e.spans)))
                    || (z == 0 && touching(2, x).any(|e| across(e.spans)))
                    || (z + 1 == CELLS && touching(3, x).any(|e| across(e.spans)))
                {
                    flood(&mut open, i, g);
                }
            }
        }
    }
    columns
        .iter()
        .enumerate()
        .map(|(i, &spans)| {
            if open[i].iter().all(|&open| open) {
                return FilledSpans::Borrowed(spans);
            }
            let mut filled = Spans::with_capacity(spans.len());
            for (k, &span) in spans.iter().enumerate() {
                let mut span = span;
                let buried = gaps[i]
                    .iter()
                    .zip(&open[i])
                    .any(|(&(above, _, _), &open)| above == k && !open);
                if buried && let Some(below) = filled.last_mut() {
                    if material(&span).fluid != 0 {
                        span.min = below.max;
                    } else {
                        below.max = span.min;
                    }
                }
                if let Some(last) = filled.last_mut()
                    && last.max == span.min
                    && last.state == span.state
                    && last.biome == span.biome
                    && last.light == span.light
                {
                    last.max = span.max;
                } else {
                    filled.push(span);
                }
            }
            FilledSpans::Owned(filled)
        })
        .collect()
}

/// Adds the parts of `segment`'s side not hidden by `neighbor`, the column
/// it faces. Parts above the neighbour's top face open air: reduced columns
/// and the seals at full-detail edges expose sides that were buried (their
/// recorded light is a cave's or none), so those take at least the sky light
/// over the top of the neighbour (or of this column, with no neighbour).
fn add_side<L: Look>(
    faces: &mut Faces<L>,
    direction: Direction,
    plane: f32,
    u0: f32,
    u1: f32,
    segment: &Segment<'_, L>,
    neighbor: &[Segment<'_, L>],
    mut side: impl FnMut() -> Material<L>,
    own_sky: u16,
) {
    let (open, sky) = neighbor.last().map_or((f32::NEG_INFINITY, own_sky), |top| {
        (f32::from(top.span.max), top.span.light & 0xff)
    });
    let mut cached = None;
    let mut add = |v0: f32, v1: f32| {
        let side = match cached {
            Some(side) => side,
            None => {
                let side = side();
                cached = Some(side);
                side
            }
        };
        let mut lit = side;
        for paint in lit.faces.iter_mut().flatten() {
            paint.light = (paint.light & 0xff00) | (paint.light & 0xff).max(sky);
        }
        let split = open.clamp(v0, v1);
        for (v0, v1, material) in [(v0, split, side), (split, v1, lit)] {
            if v0 < v1 {
                add_face(faces, direction, plane, Rect { u0, v0, u1, v1 }, material);
            }
        }
    };
    let mut floor = segment.min;
    for next in neighbor {
        if next.max <= floor
            || next.min >= segment.max
            || !hides(next.span, next.material, segment.span, segment.material)
        {
            continue;
        }
        if floor < next.min {
            add(floor, next.min.min(segment.max));
        }
        floor = floor.max(next.max);
        if floor >= segment.max {
            break;
        }
    }
    if floor < segment.max {
        add(floor, segment.max);
    }
}

/// Form maximal equal runs in each direction. The row-first result
/// covers exactly the same rectangles as merge, without two sorts.
fn merge_flat(rects: &mut Vec<Rect>, alternate: &mut Vec<Rect>, step: f32) -> bool {
    let mut rows = [0u16; 16];
    let mut cols = [0u16; 16];
    for r in rects.iter() {
        let x = (r.u0 / step) as usize;
        let z = (r.v0 / step) as usize;
        if x >= 16
            || z >= 16
            || x as f32 * step != r.u0
            || z as f32 * step != r.v0
            || r.u1 != r.u0 + step
            || r.v1 != r.v0 + step
            || rows[z] & (1 << x) != 0
        {
            return false;
        }
        rows[z] |= 1 << x;
        cols[x] |= 1 << z;
    }
    let runs = |mut lines: [u16; 16], transpose: bool, out: &mut Vec<Rect>| {
        out.clear();
        for i in 0..16 {
            while lines[i] != 0 {
                let start = lines[i].trailing_zeros();
                let width = (lines[i] >> start).trailing_ones();
                let bits = (((1u32 << width) - 1) << start) as u16;
                let border = bits | (bits >> 1) | (bits << 1);
                let mut j = i + 1;
                lines[i] &= !bits;
                while j < 16 && lines[j] & border == bits {
                    lines[j] &= !bits;
                    j += 1;
                }
                let (u0, u1) = (start as f32 * step, (start + width) as f32 * step);
                let (v0, v1) = (i as f32 * step, j as f32 * step);
                out.push(if transpose {
                    Rect {
                        u0: v0,
                        u1: v1,
                        v0: u0,
                        v1: u1,
                    }
                } else {
                    Rect { u0, u1, v0, v1 }
                });
            }
        }
    };
    runs(rows, false, rects);
    if rects.len() > 2 {
        runs(cols, true, alternate);
        if alternate.len() < rects.len() {
            std::mem::swap(rects, alternate);
        }
    }
    true
}

#[test]
fn maxless_flat_runs_preserve_every_cell_and_never_use_more_faces() {
    let mut alternate = Vec::new();
    let mut improved = 0;
    // Include a hole, a T, separate runs and every other 4x3 footprint.
    for mask in 1u32..4096 {
        let mut cells = Vec::new();
        for i in 0..12 {
            if mask & (1 << i) != 0 {
                let (u0, v0) = ((i % 4) as f32 * 2., (i / 4) as f32 * 2.);
                cells.push(Rect {
                    u0,
                    v0,
                    u1: u0 + 2.,
                    v1: v0 + 2.,
                });
            }
        }
        let mut original = cells.clone();
        merge(&mut original, None);
        assert!(merge_flat(&mut cells, &mut alternate, 2.));
        assert!(cells.len() <= original.len());
        improved += usize::from(cells.len() < original.len());
        let mut seen = 0;
        for face in cells {
            for y in face.v0 as u32 / 2..face.v1 as u32 / 2 {
                for x in face.u0 as u32 / 2..face.u1 as u32 / 2 {
                    let bit = 1 << (x + y * 4);
                    assert_eq!(seen & bit, 0);
                    seen |= bit;
                }
            }
        }
        assert_eq!(seen, mask);
    }
    assert!(improved > 0);
    let mut row: Vec<_> = (0..16)
        .map(|x| Rect {
            u0: x as f32,
            u1: x as f32 + 1.,
            v0: 15.,
            v1: 16.,
        })
        .collect();
    assert!(merge_flat(&mut row, &mut alternate, 1.));
    assert_eq!(
        row,
        [Rect {
            u0: 0.,
            u1: 16.,
            v0: 15.,
            v1: 16.
        }]
    );
    assert!(!merge_flat(&mut row, &mut alternate, 2.));
}

fn merge(rects: &mut Vec<Rect>, grid: Option<super::slices::Grid>) {
    rects.sort_unstable_by(|a, b| {
        a.v0.total_cmp(&b.v0)
            .then(a.v1.total_cmp(&b.v1))
            .then(a.u0.total_cmp(&b.u0))
            .then(a.u1.total_cmp(&b.u1))
    });
    let mut end = 0;
    for i in 0..rects.len() {
        let rect = rects[i];
        if end > 0
            && rects[end - 1].v0 == rect.v0
            && rects[end - 1].v1 == rect.v1
            && rects[end - 1].u1 == rect.u0
        {
            rects[end - 1].u1 = rect.u1;
        } else {
            rects[end] = rect;
            end += 1
        }
    }
    rects.truncate(end);
    rects.sort_unstable_by(|a, b| {
        a.u0.total_cmp(&b.u0)
            .then(a.u1.total_cmp(&b.u1))
            .then(a.v0.total_cmp(&b.v0))
            .then(a.v1.total_cmp(&b.v1))
    });
    end = 0;
    for i in 0..rects.len() {
        let rect = rects[i];
        if end > 0
            && rects[end - 1].u0 == rect.u0
            && rects[end - 1].u1 == rect.u1
            && rects[end - 1].v1 == rect.v0
            && grid.is_none_or(|g| g.end(rects[end - 1].v0) > rect.v0)
        {
            rects[end - 1].v1 = rect.v1;
        } else {
            rects[end] = rect;
            end += 1
        }
    }
    rects.truncate(end);
}
/// The widest face `emit` writes, in blocks: its UVs, counted from the face's
/// corner, must stay within `TerrainVertex::tiled`'s range.
const MAX_FACE: f32 = 1024.0;
/// A face that would be more than this many `MAX_FACE` pieces is one quad
/// whose UVs are scaled to fit: a cell of the coarsest tiles is thousands to
/// millions of blocks wide, and the texture repeats within it are far below a
/// pixel.
const MAX_PIECES: f32 = 4.0;
/// Steps along a cell of a tile cut around finer terrain, at most.
const MAX_STEPS: i32 = 32;
fn emit(mesh: &mut SectionMesh, key: (FaceKey, impl Look), rect: Rect) {
    let pieces = ((rect.u1 - rect.u0) / MAX_FACE).ceil() * ((rect.v1 - rect.v0) / MAX_FACE).ceil();
    if pieces > MAX_PIECES {
        let extent = (rect.u1 - rect.u0).max(rect.v1 - rect.v0);
        emit_quad(mesh, key, rect, (MAX_FACE / extent).min(1.0));
        return;
    }
    let mut u0 = rect.u0;
    while u0 < rect.u1 {
        let u1 = rect.u1.min(u0 + MAX_FACE);
        let mut v0 = rect.v0;
        while v0 < rect.v1 {
            let v1 = rect.v1.min(v0 + MAX_FACE);
            emit_quad(mesh, key, Rect { u0, v0, u1, v1 }, 1.0);
            v0 = v1;
        }
        u0 = u1;
    }
}
/// `uv_scale` shrinks the UVs, in blocks from the face's corner, of a face
/// too wide for them.
fn emit_quad(mesh: &mut SectionMesh, grouped: (FaceKey, impl Look), rect: Rect, uv_scale: f32) {
    let (key, look) = (grouped.0, grouped.1.words());
    mesh.note_sprite_layer(key.layer);
    let Rect { u0, v0, u1, v1 } = rect;
    let p = f32::from_bits(key.plane);
    let mut points = match key.direction {
        Direction::Up | Direction::Down => [[u0, p, v1], [u1, p, v1], [u1, p, v0], [u0, p, v0]],
        Direction::North | Direction::South => [[u0, v1, p], [u1, v1, p], [u1, v0, p], [u0, v0, p]],
        Direction::West | Direction::East => [[p, v1, u1], [p, v1, u0], [p, v0, u0], [p, v0, u1]],
    };
    if matches!(
        key.direction,
        Direction::Down | Direction::South | Direction::East
    ) {
        points.reverse()
    }
    if look != [0; 2] {
        let (looks, quads) = match key.translucent {
            true => (&mut mesh.translucent_looks, mesh.translucent.len() / 4),
            false => (&mut mesh.solid_looks, mesh.solid.len() / 4),
        };
        looks.resize(quads, crate::mesher::QuadLook::default());
        looks.push(crate::mesher::QuadLook(look));
        if key.uv == FaceUv::WaterBothSides {
            looks.push(crate::mesher::QuadLook(look));
        }
    }
    let out = if key.translucent {
        &mut mesh.translucent
    } else {
        &mut mesh.solid
    };
    // Tile origins are integer multiples of a block, so local coordinates
    // retain the world texture phase without distant-coordinate precision loss;
    // a whole number of blocks off each UV keeps it (terrain.wgsl's `tile_uv`
    // repeats the sprite per block) and counts it from the face's corner.
    // FluidRenderer reads +Z on the horizontal faces. Its wall
    // texture is twice the block size and runs +X on north, +Z on east.
    let water = matches!(key.uv, FaceUv::Water | FaceUv::WaterBothSides);
    let flow = water && !matches!(key.direction, Direction::Up | Direction::Down);
    let uv_scale = if flow { uv_scale * 0.5 } else { uv_scale };
    let uvs = points.map(|pos| match key.direction {
        Direction::Up | Direction::Down if water => [pos[0], pos[2]],
        Direction::South if flow => [-pos[0], -pos[1]],
        Direction::West if flow => [-pos[2], -pos[1]],
        Direction::Up if key.uv == FaceUv::Mirror => [pos[0], pos[2]],
        Direction::North if key.uv == FaceUv::Mirror => [-pos[0], -pos[1]],
        Direction::East if key.uv == FaceUv::Mirror => [-pos[2], -pos[1]],
        Direction::Up | Direction::Down => [pos[0], -pos[2]],
        Direction::North | Direction::South => [pos[0], -pos[1]],
        Direction::West | Direction::East => [pos[2], -pos[1]],
    });
    let corner = [0, 1].map(|i| {
        uvs.iter()
            .map(|uv| uv[i])
            .fold(f32::INFINITY, f32::min)
            .floor()
    });
    out.extend(points.into_iter().zip(uvs).map(|(pos, uv)| {
        TerrainVertex::tiled(
            pos,
            [
                (uv[0] - corner[0]) * uv_scale,
                (uv[1] - corner[1]) * uv_scale,
            ],
            key.layer,
            key.color,
            key.light,
        )
    }));
    if key.uv == FaceUv::WaterBothSides {
        // Match the near mesher's [0,3,2,1] winding. Keep the same
        // triangle diagonal even if a shader displaces the surface.
        let n = out.len();
        out.extend_from_within(n - 4..n);
        out[n + 1..].reverse();
    }
}

#[cfg(test)]
pub(super) fn vertical_water_fixture(
    key: TileKey,
    columns: &[Column],
    neighbors: &[Vec<EdgeColumn<'_>>; 4],
) -> SectionMesh {
    let refs: Vec<_> = columns.iter().map(|c| c.spans.as_slice()).collect();
    mesh_tile::<()>(
        key,
        &refs,
        &FxHashSet::default(),
        None,
        neighbors,
        &[],
        Some(CutPlanes::default()),
        None,
        tests::material,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn span(min: i16, max: i16, state: u32) -> Span {
        Span {
            min,
            max,
            state: BlockStateId(state),
            biome: 0,
            light: 240,
        }
    }
    fn columns() -> Vec<Column> {
        (0..CELLS * CELLS)
            .map(|_| Column {
                surface: None,
                spans: Spans::new(),
            })
            .collect()
    }
    pub(super) fn material(span: &Span, _: Direction, _: [i32; 2]) -> Material<()> {
        let water = span.state.0 == 2;
        Material {
            faces: [
                Some(Paint {
                    layer: span.state.0 as u16,
                    light: span.light,
                    color: u32::MAX,
                    translucent: water,
                    look: (),
                }),
                None,
            ],
            fluid: u8::from(water),
            water_inset: 0,
            occlusion: Occlusion::new(!water),
            leaf: Leaf::None,
        }
    }
    fn mesh(columns: &[Column]) -> SectionMesh {
        mesh_columns(
            TileKey {
                x: 0,
                z: 0,
                level: 0,
            },
            columns,
            &FxHashSet::default(),
            None,
            material,
        )
    }
    fn tiled_uv(v: &TerrainVertex) -> [f32; 2] {
        v.uv.map(|u| f32::from(u) / crate::mesher::TILED_UV_STEPS)
    }
    #[test]
    fn maxless_recessed_cap_shades_against_adjacent_rock_only() {
        let key = TileKey {
            x: 0,
            z: 0,
            level: 0,
        };
        let check = |level, raised, casts| {
            let mut cells = columns();
            cells[0].spans.push(span(0, 1, 1));
            cells[1].spans.push(span(0, raised, 1));
            let mesh = mesh_columns(
                TileKey { level, ..key },
                &cells,
                &FxHashSet::default(),
                None,
                |s, d, at| Material {
                    occlusion: Occlusion::new(true).with_shading(casts, true),
                    ..material(s, d, at)
                },
            );
            let quad = mesh
                .solid
                .as_chunks::<4>()
                .0
                .iter()
                .find(|q| q.iter().all(|v| v.pos[1] == 1.))
                .unwrap();
            quad[0].color
        };
        assert_eq!(check(0, 2, true), 0xffe6e6e6);
        assert_eq!(check(1, 2, true), 0xffe6e6e6);
        assert_eq!(check(0, 1, true), u32::MAX);
        assert_eq!(check(0, 2, false), u32::MAX);
        assert_eq!(check(2, 2, true), u32::MAX);
    }
    #[test]
    fn wide_faces_split_and_keep_their_texture_phase() {
        let mut mesh = SectionMesh::default();
        let key = FaceKey {
            direction: Direction::Up,
            plane: 64.0f32.to_bits(),
            overlay: 0,
            uv: FaceUv::Normal,
            layer: 1,
            light: 0,
            color: 0,
            translucent: false,
        };
        emit(
            &mut mesh,
            (key, ()),
            Rect {
                u0: 0.0,
                v0: 0.5,
                u1: 2500.0,
                v1: 16.0,
            },
        );
        // 2500 blocks: 1024 + 1024 + 452.
        assert_eq!(mesh.solid.len(), 3 * 4);
        let mut area = 0.0;
        for q in mesh.solid.as_chunks::<4>().0 {
            let x =
                |f: fn(f32, f32) -> f32, i: usize| q.iter().map(|v| v.pos[i]).reduce(f).unwrap();
            area += (x(f32::max, 0) - x(f32::min, 0)) * (x(f32::max, 2) - x(f32::min, 2));
            for v in q {
                // UVs follow the world position modulo a block.
                let uv = tiled_uv(v);
                assert_eq!((uv[0] - v.pos[0]).rem_euclid(1.0), 0.0);
                assert_eq!((uv[1] + v.pos[2]).rem_euclid(1.0), 0.0);
                assert!(uv[0] <= MAX_FACE + 1.0 && uv[1] <= MAX_FACE + 1.0);
            }
        }
        assert_eq!(area, 2500.0 * 15.5);
    }
    #[test]
    fn maxless_coarse_tiles_keep_the_gap_between_two_islands() {
        let key = TileKey {
            x: -2,
            z: 4,
            level: HEIGHTMAP_LEVEL,
        };
        let pair = [span(-135, -120, 1), span(390, 422, 3)];
        let refs = vec![pair.as_slice(); CELLS * CELLS];
        let mesh = mesh_tile(
            key,
            &refs,
            &FxHashSet::default(),
            None,
            &Default::default(),
            &[],
            Some(CutPlanes::default()),
            None,
            material,
        );
        let heights: std::collections::BTreeSet<_> =
            mesh.solid.iter().map(|v| v.pos[1] as i16).collect();
        assert_eq!(heights, [-135, -120, 390, 422].into_iter().collect());
        for quad in mesh.solid.chunks_exact(4) {
            assert!(
                quad.iter().all(|v| v.pos[1] <= -120.) || quad.iter().all(|v| v.pos[1] >= 390.)
            );
        }
    }
    #[test]
    fn maxless_floating_roof_does_not_stretch_a_tree_to_the_next_island() {
        let mut cells = columns();
        for cell in &mut cells {
            cell.spans.push(span(370, 390, 1));
        }
        cells[5 * CELLS + 5].spans = vec![span(-90, -81, 3), span(370, 390, 1)].into();
        for level in [0, 1, 2, 4, HEIGHTMAP_LEVEL] {
            let key = TileKey { x: -1, z: 0, level };
            let mesh = vertical_water_fixture(key, &cells, &Default::default());
            assert!(mesh.solid.iter().any(|v| v.pos[1] == -81.));
            for q in mesh.solid.chunks_exact(4) {
                assert!(
                    q.iter().all(|v| v.pos[1] <= -81.) || q.iter().all(|v| v.pos[1] >= 370.),
                    "pillar across open air at level {level}"
                );
            }
        }
    }

    #[test]
    fn maxless_opening_under_one_finer_edge_cell_preserves_the_floor_and_a_real_drop() {
        let key = TileKey {
            x: -2,
            z: 1,
            level: 2,
        };
        let rock = [span(-90, 390, 1)];
        let roof = [span(370, 390, 1)];
        let edge = |start, end, spans| EdgeColumn {
            start,
            end,
            spans,
            unknown: false,
        };
        // Just one block of the four-wide west edge faces open air.
        let west = vec![edge(0, 21, &rock), edge(21, 22, &roof), edge(22, 64, &rock)];
        let neighbors = [west, Vec::new(), Vec::new(), Vec::new()];
        let mut cells = columns();
        for cell in &mut cells {
            cell.spans.push(rock[0]);
        }
        for state in [3, 2] {
            for cell in &mut cells[5 * CELLS..5 * CELLS + 3] {
                cell.spans = vec![span(-90, -81, state), roof[0]].into();
            }
            let mesh = vertical_water_fixture(key, &cells, &neighbors);
            let vertices = if state == 2 {
                &mesh.translucent
            } else {
                &mesh.solid
            };
            let mut walls = vertices.as_chunks::<4>().0.iter().filter(|q| {
                normal(q).x < 0.
                    && q.iter()
                        .all(|v| v.pos[0] == 0. && (21.0..=22.).contains(&v.pos[2]))
            });
            let wall = walls.next().expect("genuine exposed drop");
            assert!(walls.next().is_none());
            assert!(wall.iter().any(|v| v.pos[1] == -90.));
            let top = if state == 2 {
                -81. - 1. / 9. - 0.001
            } else {
                -81.
            };
            assert!(wall.iter().all(|v| v.pos[1] <= top + 0.0001));
            assert!(vertices.as_chunks::<4>().0.iter().any(|q| {
                normal(q).y > 0.
                    && q.iter().all(|v| (v.pos[1] - top).abs() < 0.0001)
                    && q.iter().any(|v| v.pos[0] == 12.)
            }));
        }
    }

    #[test]
    fn maxless_enclosed_water_never_expands_to_a_floor_or_roof() {
        let mut cells = columns();
        for cell in &mut cells {
            cell.spans.push(span(0, 100, 1));
        }
        let key = TileKey {
            x: 0,
            z: 0,
            level: 3,
        };
        for (lower, upper, min, max) in [(2, 1, 0., 4.), (1, 2, 91., 100.)] {
            cells[5 * CELLS + 5].spans = vec![span(0, 4, lower), span(91, 100, upper)].into();
            let mesh = vertical_water_fixture(key, &cells, &Default::default());
            assert!(!mesh.translucent.is_empty());
            assert!(
                mesh.translucent
                    .iter()
                    .all(|v| (min..=max).contains(&v.pos[1]))
            );
        }
    }

    #[test]
    fn maxless_seals_at_near_and_finer_cutouts_stop_at_the_actual_gap() {
        let key = TileKey {
            x: 0,
            z: 0,
            level: 1,
        };
        let rock = [span(0, 100, 1)];
        let west = EdgeColumn {
            start: 0,
            end: 32,
            spans: &rock,
            unknown: false,
        };
        let edges = [vec![west], Vec::new(), Vec::new(), Vec::new()];
        // A stale solid sample behind the cut must not cause either an
        // opaque pillar or a water curtain to be emitted along the seal.
        for (x, finer) in [(0, false), (8, false), (8, true)] {
            let cx = if x == 0 { -1 } else { 0 };
            let mut covered = FxHashSet::default();
            let mut children = Vec::new();
            if finer {
                children.push(TileKey {
                    x: cx,
                    z: 0,
                    level: 0,
                });
            } else {
                covered.insert((cx, 0));
            }
            for state in [2, 3] {
                let spans = [span(0, 4, 1), span(4, 8, state), span(91, 100, 1)];
                let mut refs = vec![rock.as_slice(); CELLS * CELLS];
                refs[5 * CELLS + x] = &spans;
                let mesh = mesh_tile(
                    key,
                    &refs,
                    &covered,
                    None,
                    &edges,
                    &children,
                    Some(CutPlanes::default()),
                    None,
                    material,
                );
                let seal = |q: &[TerrainVertex; 4]| {
                    q.iter().all(|v| v.pos[0] == (2 * x) as f32)
                        && q.iter().any(|v| v.pos[2] < 11.)
                        && q.iter().any(|v| v.pos[2] > 11.)
                };
                let mut lower = false;
                for q in mesh.solid.as_chunks::<4>().0.iter().filter(|q| seal(q)) {
                    lower |= q.iter().all(|v| v.pos[1] <= 8.);
                    assert!(q.iter().all(|v| v.pos[1] <= 8.) || q.iter().all(|v| v.pos[1] >= 91.));
                }
                assert!(lower, "missing opaque seal");
                assert!(!mesh.translucent.as_chunks::<4>().0.iter().any(seal));
                if state == 2 {
                    assert!(
                        mesh.translucent
                            .iter()
                            .any(|v| v.pos[1] > 7. && v.pos[1] < 8.)
                    );
                }
            }
        }
    }

    #[test]
    fn maxless_writer_cuts_have_no_false_lids_or_lowered_water_edges() {
        for (level, state) in [(2, 1), (2, 2), (0, 2), (1, 2)] {
            let key = TileKey { x: 0, z: 0, level };
            let block = [span(-16, 32, state)];
            let mut refs = vec![&[][..]; CELLS * CELLS];
            refs[CELLS * 8 + 8] = &block;
            let render = |cuts| {
                mesh_tile(
                    key,
                    &refs,
                    &FxHashSet::default(),
                    None,
                    &Default::default(),
                    &[],
                    Some(cuts),
                    None,
                    material,
                )
            };
            let ordinary = render(CutPlanes::default());
            let clipped = render(CutPlanes {
                bottom: Some(-16),
                top: Some(32),
            });
            let faces = |mesh: &SectionMesh| mesh.solid.len() + mesh.translucent.len();
            let cap_vertices = if level <= 1 { 12 } else { 8 };
            assert_eq!(faces(&ordinary), faces(&clipped) + cap_vertices);
            assert!(faces(&clipped) >= 16);
            for quad in clipped
                .solid
                .chunks_exact(4)
                .chain(clipped.translucent.chunks_exact(4))
            {
                assert!(quad.iter().any(|v| v.pos[1] == -16.0));
                assert!(quad.iter().any(|v| v.pos[1] == 32.0));
            }
        }
    }

    #[test]
    fn far_columns_are_heightmaps_of_their_surface_and_water() {
        let fluid = |s: &Span| s.state.0 == 2;
        let strata = Column {
            surface: None,
            spans: vec![span(0, 60, 1), span(60, 63, 3), span(63, 64, 4)].into(),
        };
        let flat = heightmap(&strata.spans, fluid);
        assert_eq!(flat, [span(-64, 64, 4)]);
        let sea = Column {
            surface: None,
            spans: vec![span(0, 50, 1), span(50, 62, 2)].into(),
        };
        let flat = heightmap(&sea.spans, fluid);
        assert_eq!(flat, [span(-64, 50, 1), span(50, 62, 2)]);
        assert!(heightmap(&columns()[0].spans, fluid).is_empty());
        // A rolling landscape of strata: far tiles need a fraction of the quads.
        let rolling: Vec<Column> = (0..CELLS * CELLS)
            .map(|i| {
                let top = 64 + (i * 7 % 5) as i16;
                Column {
                    surface: None,
                    spans: vec![
                        span(0, top - 4, 1),
                        span(top - 4, top - 1, 3),
                        span(top - 1, top, 4),
                    ]
                    .into(),
                }
            })
            .collect();
        let quads = |level| {
            let key = TileKey { x: 0, z: 0, level };
            let mesh = mesh_columns(key, &rolling, &FxHashSet::default(), None, material);
            mesh.solid.len() / 4
        };
        let (voxel, height) = (quads(HEIGHTMAP_LEVEL - 1), quads(HEIGHTMAP_LEVEL));
        assert!(height * 3 < voxel * 2, "{height} quads against {voxel}");
    }
    #[test]
    fn world_sized_faces_are_one_quad_with_uvs_that_fit() {
        let mut mesh = SectionMesh::default();
        let key = FaceKey {
            direction: Direction::Up,
            plane: 64.0f32.to_bits(),
            overlay: 0,
            uv: FaceUv::Normal,
            layer: 1,
            light: 0,
            color: 0,
            translucent: false,
        };
        let size = 4_194_304.0;
        emit(
            &mut mesh,
            (key, ()),
            Rect {
                u0: 0.0,
                v0: 0.0,
                u1: size,
                v1: size / 2.0,
            },
        );
        assert_eq!(mesh.solid.len(), 4);
        let corners: Vec<[f32; 3]> = mesh.solid.iter().map(|v| v.pos).collect();
        assert!(
            corners.iter().any(|p| p[0] == size && p[2] == size / 2.0),
            "{corners:?}"
        );
        let top = mesh
            .solid
            .iter()
            .map(tiled_uv)
            .fold(0.0f32, |m, uv| m.max(uv[0]).max(uv[1]));
        assert!(top <= MAX_FACE + 1.0, "UV reaches {top}");
        assert!(
            top > MAX_FACE / 4.0,
            "the texture still repeats across the face"
        );
    }
    fn normal(q: &[TerrainVertex; 4]) -> glam::Vec3 {
        let p = |i: usize| glam::Vec3::from(q[i].pos);
        (p(1) - p(0)).cross(p(2) - p(0))
    }
    /// Far faces that differ only in their block's light level stay apart, each keeping its own:
    /// the level is in the vertex colour, where a pack reads `emission` with no looks.
    #[test]
    fn far_faces_of_other_light_levels_stay_apart() {
        // A checkerboard of states 1 and 3: the same face, giving off `levels` by state.
        fn painted(span: &Span, levels: [u8; 2]) -> Material<()> {
            let level = levels[usize::from(span.state.0 == 3)];
            let paint = Paint {
                layer: 1,
                light: span.light,
                color: crate::mesher::giving_off(u32::MAX, level),
                translucent: false,
                look: (),
            };
            Material {
                faces: [Some(paint), None],
                fluid: 0,
                water_inset: 0,
                occlusion: Occlusion::new(true),
                leaf: Leaf::None,
            }
        }
        let mut columns = columns();
        for (i, column) in columns.iter_mut().enumerate() {
            let state = if (i % CELLS + i / CELLS).is_multiple_of(2) {
                3
            } else {
                1
            };
            column.spans = vec![span(0, 4, state)].into();
        }
        let refs: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
        let key = TileKey {
            x: 0,
            z: 0,
            level: 0,
        };
        let (no_edges, set) = (Default::default(), FxHashSet::default());
        let mesh = |levels: [u8; 2]| {
            mesh_columns_with_edges::<()>(key, &refs, &set, None, &no_edges, &[], |s, _, _| {
                painted(s, levels)
            })
        };
        // The top faces: each one's cell (from its centre) and level.
        let tops = |mesh: &SectionMesh| {
            let top = mesh.solid.iter().map(|v| v.pos[1]).fold(f32::MIN, f32::max);
            let (lo, hi) = mesh.solid.iter().fold((f32::MAX, f32::MIN), |(lo, hi), v| {
                (
                    lo.min(v.pos[0]).min(v.pos[2]),
                    hi.max(v.pos[0]).max(v.pos[2]),
                )
            });
            let cell = (hi - lo) / CELLS as f32;
            let quads = mesh.solid.as_chunks::<4>().0;
            quads
                .iter()
                .filter(|q| q.iter().all(|v| v.pos[1] == top))
                .map(|q| {
                    let centre = |k: usize| q.iter().map(|v| v.pos[k]).sum::<f32>() / 4.0;
                    let at = |k: usize| ((centre(k) - lo) / cell) as i32;
                    ((at(0), at(2)), 15 - (q[0].color >> 28))
                })
                .collect::<FxHashMap<(i32, i32), u32>>()
        };
        // Both states at one level, unlit or lit, the top merges and keeps that level; at two,
        // every cell is its own face with its own state's: state 3's (x + z even) 12, state 1's 0.
        for level in [0, 5] {
            let alike = tops(&mesh([level, level]));
            assert!(alike.len() < CELLS * CELLS, "{level}: {alike:?}");
            assert!(
                alike.values().all(|&l| l == u32::from(level)),
                "{level}: {alike:?}"
            );
        }
        let lit = tops(&mesh([0, 12]));
        assert_eq!(lit.len(), CELLS * CELLS, "{lit:?}");
        for (&(x, z), &level) in &lit {
            let want = if (x + z) % 2 == 0 { 12 } else { 0 };
            assert_eq!(level, want, "cell {:?}", (x, z));
        }
    }
    /// A far tile's looks: each face's look gives back its vertex colour (the Overworld's
    /// shades, no ambient occlusion; the Nether's shades differ only in its look), and the
    /// looks stay with their quads through the merge, the solid sort and the compact layout.
    #[test]
    fn far_looks_follow_their_quads_and_give_back_their_colour() {
        let shade = |d: Direction| match d {
            Direction::Up => 1.0,
            Direction::Down => 0.5,
            Direction::North | Direction::South => 0.8,
            Direction::West | Direction::East => 0.6,
        };
        for rgb in [0xffffff, 0x91bd59, 0x3f76e4, 0x010203] {
            for d in Direction::ALL {
                let [a, ao] = far_look(1, rgb, d, false);
                assert_eq!((ao, a >> 27 & 7), (u32::MAX, d as u32));
                let s = crate::mesher::SHADES[(a >> 24 & 7) as usize - 1];
                let nether = far_look(2, rgb, d, false)[0];
                let n = crate::mesher::SHADES[(nether >> 24 & 7) as usize - 1];
                assert_eq!(n, crate::mesher::cardinal_shade(true, d));
                for shift in [0, 8, 16] {
                    let vertex = (((rgb >> (16 - shift)) & 255) as f32 * shade(d)) as u32;
                    let look = ((255.0 * s) as u32) * (a >> shift & 255) / 255;
                    assert!(
                        vertex.abs_diff(look) <= 1,
                        "{rgb:06x} {d:?}: {vertex} {look}"
                    );
                }
            }
            assert_eq!(far_look(0, rgb, Direction::Up, false), [0; 2]);
        }
        // Each paint's look names its layer and face.
        let looked = |span: &Span, direction: Direction, _: [i32; 2]| {
            let water = span.state.0 == 2;
            let paint = Paint {
                layer: span.state.0 as u16,
                light: span.light,
                color: u32::MAX,
                translucent: water,
                look: [span.state.0, direction as u32],
            };
            Material {
                faces: [Some(paint), None],
                fluid: u8::from(water),
                water_inset: 0,
                occlusion: Occlusion::new(!water),
                leaf: Leaf::None,
            }
        };
        let mut columns = columns();
        for (i, column) in columns.iter_mut().enumerate() {
            let (x, z) = (i % CELLS, i / CELLS);
            let top = 4 + (x as i16 % 5) * 2 + (z as i16 % 3);
            let state = if (x + z) % 7 == 0 { 3 } else { 1 };
            let light = if x % 4 == 0 { 16 } else { 240 };
            column.spans = vec![
                Span {
                    light,
                    ..span(0, top, state)
                },
                span(top, 12.max(top + 1), 2),
            ]
            .into();
        }
        let key = TileKey {
            x: 0,
            z: 0,
            level: 0,
        };
        let refs: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
        let no_edges = Default::default();
        let mut mesh = mesh_columns_with_edges::<[u32; 2]>(
            key,
            &refs,
            &FxHashSet::default(),
            None,
            &no_edges,
            &[],
            looked,
        );
        mesh.sort_solid();
        // As `lod::packed::lay_out` lays a tile out, whatever the switches here.
        let packed = crate::lod::packed::layout(&mesh.solid);
        let face = |q: &[TerrainVertex; 4]| {
            let n = normal(q);
            let d = [
                (n.y < 0.0, Direction::Down),
                (n.y > 0.0, Direction::Up),
                (n.z < 0.0, Direction::North),
                (n.z > 0.0, Direction::South),
                (n.x < 0.0, Direction::West),
                (n.x > 0.0, Direction::East),
            ];
            d.into_iter().find(|(on, _)| *on).unwrap().1 as u32
        };
        for (vertices, looks) in [
            (&mesh.solid, &mesh.solid_looks),
            (&mesh.translucent, &mesh.translucent_looks),
        ] {
            let quads = vertices.as_chunks::<4>().0;
            assert!(quads.len() > 20 && looks.len() == quads.len());
            for (q, look) in quads.iter().zip(looks) {
                let [layer, direction] = look.0;
                assert_eq!(layer, u32::from(q[0].layer));
                // A quad's winding gives its normal against the face it shows.
                let n = face(q);
                assert!(n == direction || n == direction ^ 1, "{n} {direction}");
            }
        }
        // Record r of the compact layout is quad r, which puts quad r's look at slot r.
        assert!(!packed.is_empty());
        for (r, words) in packed.iter().take(mesh.solid_looks.len()).enumerate() {
            if let Some(corners) = crate::lod::packed::corners(*words) {
                let quad = mesh.solid.as_chunks::<4>().0[r];
                assert_eq!(
                    bytemuck::cast::<_, [[u32; 6]; 4]>(corners),
                    bytemuck::cast::<_, [[u32; 6]; 4]>(quad)
                );
            }
        }
    }
    /// Tiles without looks keep their paints, materials, segments and face keys at their sizes
    /// before looks (6904ad3cd5: 12, 28, 48 and 16 bytes), and mesh as they did: the same quads
    /// as grouped with a look that is none, and no looks.
    #[test]
    fn far_face_word_order_preserves_keys_light_cutouts_and_looks() {
        let mut keys = Vec::new();
        for direction in Direction::ALL {
            for i in 0..512u32 {
                let key = FaceKey {
                    direction,
                    plane: i.wrapping_mul(0x9e37_79b1),
                    overlay: (i % 2) as u8,
                    translucent: i >= 256,
                    uv: if i & 4 != 0 {
                        FaceUv::Mirror
                    } else {
                        FaceUv::Normal
                    },
                    layer: u16::MAX - i as u16,
                    light: (i.rotate_left(8) | 0x73) as u16,
                    color: i.wrapping_mul(0xffaa_9635),
                };
                for item in [
                    key,
                    FaceKey { color: 0, ..key },
                    FaceKey {
                        translucent: !key.translucent,
                        ..key
                    },
                    FaceKey {
                        uv: if key.uv == FaceUv::Mirror {
                            FaceUv::Normal
                        } else {
                            FaceUv::Mirror
                        },
                        ..key
                    },
                    FaceKey {
                        uv: FaceUv::Water,
                        ..key
                    },
                    FaceKey {
                        uv: FaceUv::WaterBothSides,
                        ..key
                    },
                ] {
                    assert!(FaceKey::from_order(item.order()) == item);
                    keys.push((item, [1u32, i]));
                    keys.push((item, [0, i]));
                }
            }
        }
        keys.sort_unstable();
        assert!(keys.into_iter().map(|(k, v)| (k.order(), v)).is_sorted());
    }

    #[test]
    fn far_cutout_cube_uses_the_leaf_models_texture_axes() {
        let rect = Rect {
            u0: 2.,
            u1: 3.,
            v0: -7.,
            v1: -6.,
        };
        for (direction, leaf) in Direction::ALL
            .into_iter()
            .flat_map(|d| [(d, Leaf::Shell), (d, Leaf::Opaque)])
        {
            let paint = Paint {
                layer: if leaf == Leaf::Opaque {
                    7 | OPAQUE_LAYER
                } else {
                    7
                },
                light: 0xf0,
                color: 0xff00aa11,
                translucent: false,
                look: (),
            };
            let mat = Material {
                faces: [Some(paint), None],
                occlusion: Occlusion::new(true),
                fluid: 0,
                water_inset: 0,
                leaf,
            };
            let mut faces = Faces::new();
            add_face(&mut faces, direction, 1., rect, mat);
            let ((order, look), rect) = faces[0];
            let mut mesh = SectionMesh::default();
            emit_quad(&mut mesh, (FaceKey::from_order(order), look), rect, 1.);
            let quad: &[TerrainVertex; 4] = mesh.solid.as_slice().try_into().unwrap();
            for v in quad {
                let [x, y, z] = v.pos;
                let uv = match direction {
                    Direction::Up => [x - 2., z + 7.],
                    Direction::Down => [x - 2., -6. - z],
                    Direction::North => [3. - x, -6. - y],
                    Direction::South => [x - 2., -6. - y],
                    Direction::East => [3. - z, -6. - y],
                    Direction::West => [z - 2., -6. - y],
                };
                assert_eq!(v.uv, uv.map(|n| (n * 32.) as u16), "{direction:?}");
            }
            let words = crate::lod::packed::pack(quad).unwrap();
            let decoded = crate::lod::packed::corners(words).unwrap();
            assert_eq!(bytemuck::bytes_of(quad), bytemuck::bytes_of(&decoded));
        }
    }

    #[test]
    fn tiles_without_looks_keep_their_sizes_and_their_mesh() {
        use std::mem::size_of;
        let sizes = [
            size_of::<Paint<()>>(),
            size_of::<Material<()>>(),
            size_of::<Segment<'_, ()>>(),
            size_of::<(FaceKey, ())>(),
        ];
        assert_eq!(sizes, [12, 28, 48, 16]);
        fn plain<L: Look>(span: &Span, _: Direction, _: [i32; 2]) -> Material<L> {
            let water = span.state.0 == 2;
            let paint = Paint {
                layer: span.state.0 as u16,
                light: span.light,
                color: u32::MAX,
                translucent: water,
                look: L::make(|| [0; 2]),
            };
            Material {
                faces: [Some(paint), None],
                fluid: u8::from(water),
                water_inset: 0,
                occlusion: Occlusion::new(!water),
                leaf: Leaf::None,
            }
        }
        let mut columns = columns();
        for (i, column) in columns.iter_mut().enumerate() {
            let top = 4 + (i as i16 % 5) * 2 + (i as i16 / 16 % 3);
            column.spans = vec![
                span(0, top, 1 + (i % 7 == 0) as u32),
                span(top, 12.max(top + 1), 2),
            ]
            .into();
        }
        let key = TileKey {
            x: 0,
            z: 0,
            level: 0,
        };
        let refs: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
        let no_edges = Default::default();
        let set = FxHashSet::default();
        let plain_mesh =
            mesh_columns_with_edges::<()>(key, &refs, &set, None, &no_edges, &[], plain);
        let looked =
            mesh_columns_with_edges::<[u32; 2]>(key, &refs, &set, None, &no_edges, &[], plain);
        assert!(plain_mesh.solid.len() > 80 && !plain_mesh.translucent.is_empty());
        for (a, b) in [
            (&plain_mesh.solid, &looked.solid),
            (&plain_mesh.translucent, &looked.translucent),
        ] {
            assert_eq!(
                bytemuck::cast_slice::<_, u8>(a),
                bytemuck::cast_slice::<_, u8>(b)
            );
        }
        assert!(plain_mesh.solid_looks.is_empty() && plain_mesh.translucent_looks.is_empty());
    }
    /// Every solid quad the mesher emits packs into a far record, and the
    /// record gives the quad back bit for bit (`lod::packed`).
    ///
    /// `lod::packed`'s own tests check its records against its own copy of what
    /// `emit_quad` does, which would pass just as well if the two had drifted
    /// apart. This checks them against the real mesher, over terrain that makes
    /// faces of every axis and winding: a hill of varied heights, a material
    /// boundary, a light boundary and water.
    #[test]
    fn every_quad_the_mesher_emits_packs_and_comes_back() {
        let mut columns = columns();
        for (i, column) in columns.iter_mut().enumerate() {
            let (x, z) = (i % CELLS, i / CELLS);
            let top = 4 + (x as i16 % 5) * 2 + (z as i16 % 3);
            let state = if (x + z) % 7 == 0 { 3 } else { 1 };
            let light = if x % 4 == 0 { 16 } else { 240 };
            column.spans = vec![
                Span {
                    light,
                    ..span(0, top, state)
                },
                // Water over the lower ground, for the fluid faces too.
                span(top, 12.max(top + 1), 2),
            ]
            .into();
        }
        let mesh = mesh(&columns);
        let quads = mesh.solid.as_chunks::<4>().0;
        assert!(
            quads.len() > 50,
            "{} quads is too few to say much",
            quads.len()
        );
        for (i, quad) in quads.iter().enumerate() {
            let words = crate::lod::packed::pack(quad)
                .unwrap_or_else(|| panic!("quad {i} of {} did not pack", quads.len()));
            let back = crate::lod::packed::corners(words)
                .unwrap_or_else(|| panic!("quad {i}'s record names no face"));
            assert_eq!(
                bytemuck::cast::<_, [[u32; 6]; 4]>(back),
                bytemuck::cast::<_, [[u32; 6]; 4]>(*quad),
                "quad {i} came back changed"
            );
        }
    }

    #[test]
    fn flat_solid_cube_merges_to_six_faces_with_block_scaled_uvs() {
        let mut columns = columns();
        for column in &mut columns {
            column.spans = vec![span(0, 16, 1)].into()
        }
        let mesh = mesh(&columns);
        assert_eq!(mesh.solid.len(), 6 * 4);
        assert!(mesh.translucent.is_empty());
        for q in mesh.solid.as_chunks::<4>().0.iter() {
            let center = q
                .iter()
                .map(|v| glam::Vec3::from(v.pos))
                .sum::<glam::Vec3>()
                / 4.0;
            assert!(normal(q).dot(center - glam::Vec3::splat(8.0)) > 0.0);
            assert_eq!(
                q.iter()
                    .map(|v| tiled_uv(v)[0])
                    .fold(f32::NEG_INFINITY, f32::max)
                    - q.iter()
                        .map(|v| tiled_uv(v)[0])
                        .fold(f32::INFINITY, f32::min),
                16.0
            );
            assert_eq!(
                q.iter()
                    .map(|v| tiled_uv(v)[1])
                    .fold(f32::NEG_INFINITY, f32::max)
                    - q.iter()
                        .map(|v| tiled_uv(v)[1])
                        .fold(f32::INFINITY, f32::min),
                16.0
            );
        }
    }
    #[test]
    fn gaps_and_real_bottoms_remain_open_without_floor_curtains() {
        let mut columns = columns();
        columns[0].spans = vec![span(3, 5, 1), span(8, 9, 1)].into();
        let mesh = mesh(&columns);
        assert_eq!(mesh.solid.len(), 12 * 4);
        assert!(
            mesh.solid
                .iter()
                .all(|v| (3.0..=5.0).contains(&v.pos[1]) || (8.0..=9.0).contains(&v.pos[1]))
        );
        assert!(
            mesh.solid
                .as_chunks::<4>()
                .0
                .iter()
                .any(|q| q.iter().all(|v| v.pos[1] == 8.0) && normal(q).y < 0.0)
        );
    }
    #[test]
    fn neighbor_hides_only_its_occupied_side_intervals() {
        let mut columns = columns();
        columns[0].spans = vec![span(0, 10, 1)].into();
        columns[1].spans = vec![span(0, 3, 1), span(7, 10, 1)].into();
        let mesh = mesh(&columns);
        let opening: Vec<_> = mesh
            .solid
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|q| q.iter().all(|v| v.pos[0] == 1.0) && normal(q).x > 0.0)
            .collect();
        assert_eq!(opening.len(), 1);
        assert_eq!(
            opening[0]
                .iter()
                .map(|v| v.pos[1])
                .fold(f32::INFINITY, f32::min),
            3.0
        );
        assert_eq!(
            opening[0]
                .iter()
                .map(|v| v.pos[1])
                .fold(f32::NEG_INFINITY, f32::max),
            7.0
        );
    }
    #[test]
    fn maxless_seal_at_the_near_boundary_keeps_the_shadow_below_the_island_cap() {
        let mut cells = columns();
        cells[0].spans = vec![
            Span {
                light: 0xb000,
                ..span(193, 254, 1)
            },
            span(254, 258, 1),
        ]
        .into();
        let columns: Vec<_> = cells.iter().map(|c| c.spans.as_slice()).collect();
        let mesh = mesh_tile(
            TileKey {
                x: 9,
                z: 3,
                level: 0,
            },
            &columns,
            &[(8, 3)].into_iter().collect(),
            None,
            &Default::default(),
            &[],
            Some(CutPlanes::default()),
            None,
            material,
        );
        let west: Vec<_> = mesh
            .solid
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|q| normal(q).x < 0.0)
            .collect();
        for y in 193..258 {
            let at = y as f32 + 0.5;
            let mut sides = west
                .iter()
                .filter(|q| q.iter().any(|v| v.pos[1] < at) && q.iter().any(|v| v.pos[1] > at));
            let wall = sides.next().expect("no hole at the near boundary");
            assert!(sides.next().is_none());
            let expected = if y < 254 { 0xb000 } else { 0xf0 };
            assert!(wall.iter().all(|v| v.light == expected), "seal at {y}");
        }
    }

    #[test]
    fn exposed_buried_sides_take_the_sky_light_over_their_neighbor() {
        let mut columns = columns();
        let dark = |min, max| Span {
            light: 0,
            ..span(min, max, 1)
        };
        // A reduced column whose lower blocks were buried (no light), next to
        // a lower column, and to one with a cave below its top.
        columns[0].spans = vec![dark(0, 9), span(9, 10, 1)].into();
        columns[1].spans = vec![span(0, 4, 1)].into();
        columns[CELLS].spans = vec![span(0, 2, 1), span(6, 12, 1)].into();
        let mesh = mesh(&columns);
        let quads = mesh.solid.as_chunks::<4>().0;
        let bounds = |q: &[TerrainVertex; 4]| {
            let ys = q.iter().map(|v| v.pos[1]);
            (
                ys.clone().fold(f32::INFINITY, f32::min),
                ys.fold(0.0, f32::max),
            )
        };
        // Over the lower neighbour: open air, lit like its top.
        let open: Vec<_> = quads
            .iter()
            .filter(|q| q.iter().all(|v| v.pos[0] == 1.0 && v.pos[2] <= 1.0) && normal(q).x > 0.0)
            .collect();
        assert_eq!(open.len(), 1);
        assert_eq!(bounds(open[0]), (4.0, 10.0));
        assert!(open[0].iter().all(|v| v.light == 240));
        // Into the cave: its recorded light.
        let cave: Vec<_> = quads
            .iter()
            .filter(|q| q.iter().all(|v| v.pos[2] == 1.0 && v.pos[0] <= 1.0) && normal(q).z > 0.0)
            .collect();
        assert_eq!(cave.len(), 1);
        assert_eq!(bounds(cave[0]), (2.0, 6.0));
        assert!(cave[0].iter().all(|v| v.light == 0));
    }
    #[test]
    fn maxless_layered_leaves_keep_their_interior_without_capping_window_cuts() {
        let stacks = [span(-2, 1, 3)];
        let mut columns = [&[][..]; CELLS * CELLS];
        columns[5] = &stacks;
        columns[6] = &stacks;
        for (leaf, expected) in [(Leaf::Layers, 2), (Leaf::Shell, 0)] {
            let mesh = mesh_tile(
                TileKey {
                    x: 0,
                    z: 0,
                    level: 0,
                },
                &columns,
                &FxHashSet::default(),
                None,
                &Default::default(),
                &[],
                Some(CutPlanes {
                    bottom: Some(-2),
                    top: Some(1),
                }),
                None,
                |span, d, at| Material {
                    leaf,
                    ..material(span, d, at)
                },
            );
            let planes = |axis: usize, plane: f32| {
                mesh.solid
                    .chunks_exact(4)
                    .filter(|q| q.iter().all(|v| v.pos[axis] == plane))
                    .count()
            };
            for y in [-2., 1.] {
                assert_eq!(planes(1, y), 0);
            }
            for y in [-1., 0.] {
                assert_eq!(planes(1, y), expected);
            }
            assert_eq!(planes(0, 6.), expected);
        }
    }
    #[test]
    fn maxless_cutout_leaves_expose_enclosed_ground_through_the_roof_or_side() {
        let (x, z) = (7, 6);
        let i = z * CELLS + x;
        for level in [0, 1] {
            for roof in [false, true] {
                let mut grid = columns();
                for column in &mut grid {
                    column.spans.push(span(0, 20, 1));
                }
                // The gap continues one cell past the window. Preserve its
                // whole floor, even through a single patch of leaves.
                for col in &mut grid[i..=i + 1] {
                    col.spans = vec![span(0, 5, 1), span(10, 20, 1)].into();
                }
                if roof {
                    grid[i].spans[1].state = BlockStateId(3);
                } else {
                    grid[i - 1].spans[0].state = BlockStateId(3);
                }
                for cutout in [false, true] {
                    let mesh = mesh_columns(
                        TileKey { x: 0, z: 0, level },
                        &grid,
                        &FxHashSet::default(),
                        None,
                        |s, dir, at| {
                            let mut m = material(s, dir, at);
                            if s.state.0 == 3 {
                                m.leaf = if cutout { Leaf::Shell } else { Leaf::Opaque };
                            }
                            m
                        },
                    );
                    let floor = mesh
                        .solid
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .find(|q| q.iter().all(|v| v.pos[1] == 5.));
                    assert_eq!(floor.is_some(), cutout, "roof={roof}, level={level}");
                    if let Some(q) = floor {
                        assert_eq!(q[1].pos[0] - q[0].pos[0], (2 << level) as f32);
                    }
                }
            }
        }
    }
    #[test]
    fn air_under_a_canopy_stays_open_through_a_clearing() {
        let column = |spans: Vec<Span>| Column {
            surface: None,
            spans: spans.into(),
        };
        // The tile's neighbours are solid hills: no open air from the sides.
        let hill_column = column(vec![span(0, 20, 1)]);
        let hill = || EdgeColumn {
            start: 0,
            end: CELLS as i32,
            spans: hill_column.spans.as_slice(),
            unknown: false,
        };
        let neighbors = [vec![hill()], vec![hill()], vec![hill()], vec![hill()]];
        let fill = |columns: &[Column]| -> Vec<Vec<Span>> {
            let columns: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
            fill_buried_gaps(
                &columns,
                &neighbors,
                1,
                false,
                |_, _| true,
                |s| material(s, Direction::Up, [0; 2]),
            )
            .iter()
            .map(|filled| filled.as_slice().to_vec())
            .collect()
        };
        let mut forest = vec![column(vec![span(0, 5, 1), span(10, 14, 3)]); CELLS * CELLS];
        // A closed canopy hides the floor: filling it under there shows nowhere.
        assert!(fill(&forest).iter().all(|spans| spans[0].max == 10));
        // One clearing lets the sky in: the air under every tree stays air,
        // not a pillar of the floor block up to the leaves.
        forest[5 * CELLS + 5] = column(vec![span(0, 5, 1)]);
        let filled = fill(&forest);
        for (filled, column) in filled.iter().zip(&forest) {
            assert_eq!(filled.as_slice(), column.spans.as_slice());
        }
        // A cave two columns wide sealed in rock is still filled.
        let mut rock = vec![column(vec![span(0, 20, 1)]); CELLS * CELLS];
        for cave in [5 * CELLS + 5, 5 * CELLS + 6] {
            rock[cave] = column(vec![span(0, 8, 1), span(12, 20, 1)]);
        }
        assert!(
            fill(&rock)
                .iter()
                .all(|spans| spans.as_slice() == [span(0, 20, 1)])
        );
    }
    #[test]
    fn caves_no_neighbor_sees_into_add_no_faces() {
        let mut columns = columns();
        for column in &mut columns {
            column.spans = vec![span(0, 20, 1)].into();
        }
        let cave = 5 * CELLS + 5;
        columns[cave].spans = vec![span(0, 8, 1), span(12, 20, 1)].into();
        let at = |mesh: &SectionMesh, y: f32| {
            mesh.solid
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|q| q.iter().all(|v| v.pos[1] == y))
                .count()
        };
        // Closed on every side: filled, no floor or ceiling.
        let closed = mesh(&columns);
        assert_eq!((at(&closed, 8.0), at(&closed, 12.0)), (0, 0));
        assert!(
            closed
                .solid
                .iter()
                .all(|v| v.pos[1] == 0.0 || v.pos[1] == 20.0)
        );
        // A lower neighbour's open air looks in: the cave stays.
        columns[cave + 1].spans = vec![span(0, 10, 1)].into();
        let open = mesh(&columns);
        assert_eq!((at(&open, 8.0), at(&open, 12.0)), (1, 1));
        // Kelp leaves a gap in water: water fills it, without inner faces.
        for column in &mut columns {
            column.spans = vec![span(0, 5, 1), span(5, 10, 2)].into();
        }
        columns[cave].spans = vec![span(0, 5, 1), span(5, 7, 2), span(8, 10, 2)].into();
        let water = mesh(&columns);
        assert!(
            water
                .translucent
                .iter()
                .all(|v| v.pos[1] != 7.0 && v.pos[1] != 8.0)
        );
        let uniform = mesh(&vec![columns[0].clone(); CELLS * CELLS]);
        assert_eq!(water.translucent.len(), uniform.translucent.len());
    }
    #[test]
    fn greedy_faces_preserve_material_and_light_boundaries() {
        let mut columns = columns();
        columns[0].spans = vec![span(0, 1, 1)].into();
        columns[1].spans = vec![span(0, 1, 3)].into();
        columns[2].spans = vec![Span {
            light: 16,
            ..span(0, 1, 3)
        }]
        .into();
        let mesh = mesh(&columns);
        let tops: Vec<_> = mesh
            .solid
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|q| normal(q).y > 0.0)
            .collect();
        assert_eq!(tops.len(), 3);
        assert_eq!(tops.iter().filter(|q| q[0].layer == 3).count(), 2);
        assert_eq!(tops.iter().filter(|q| q[0].light == 16).count(), 1);
        assert!(!mesh.solid.as_chunks::<4>().0.iter().any(|q| {
            normal(q).x != 0.0 && q.iter().all(|v| v.pos[0] == 1.0 || v.pos[0] == 2.0)
        }));
    }
    #[test]
    fn water_keeps_ground_surface_and_culls_shared_fluid_faces() {
        let mut columns = columns();
        columns[0].spans = vec![span(0, 3, 1), span(3, 6, 2)].into();
        columns[1].spans = columns[0].spans.clone();
        let mesh = mesh(&columns);
        assert!(
            mesh.solid
                .as_chunks::<4>()
                .0
                .iter()
                .any(|q| q.iter().all(|v| v.pos[1] == 3.0) && normal(q).y > 0.0)
        );
        assert!(
            mesh.translucent
                .as_chunks::<4>()
                .0
                .iter()
                .all(|q| !(q.iter().all(|v| v.pos[0] == 1.0) && normal(q).x != 0.0))
        );
        assert!(mesh.translucent.as_chunks::<4>().0.iter().any(|q| {
            q.iter()
                .all(|v| (v.pos[1] - (5.0 + 8.0 / 9.0 - 0.001)).abs() < 0.00001)
                && normal(q).y > 0.0
        }));
    }
    #[test]
    fn merged_water_has_a_surface_from_below_and_flow_oriented_walls() {
        let mut grid = columns();
        for c in &mut grid[0..2] {
            c.spans = vec![span(-3, -2, 1), span(-2, -1, 2)].into();
        }
        let fine = mesh(&grid);
        let quads = fine.translucent.as_chunks::<4>().0;
        // One 2x1 cap, no shared wall or bottom. The reverse winding
        // is culled from above and visible from below.
        assert_eq!(quads.len(), 10);
        for pair in quads.chunks_exact(2) {
            let [a, b] = [pair[0], pair[1]];
            assert_eq!(normal(&a), -normal(&b));
            for (v, back) in a.iter().zip([&b[0], &b[3], &b[2], &b[1]]) {
                assert_eq!(bytemuck::bytes_of(v), bytemuck::bytes_of(back));
                let [x, y, z] = v.pos;
                let n = normal(&a);
                let uv = if n.y > 0. {
                    [x, z]
                } else {
                    let u = if n.z < 0. {
                        x
                    } else if n.z > 0. {
                        2. - x
                    } else if n.x < 0. {
                        1. - z
                    } else {
                        z
                    };
                    [u * 0.5, (-1. - y) * 0.5]
                };
                for (actual, expected) in tiled_uv(v).into_iter().zip(uv) {
                    assert!((actual - expected).abs() <= 1. / 64.);
                }
            }
        }
        let coarse = mesh_columns(
            TileKey {
                x: 0,
                z: 0,
                level: 2,
            },
            &grid,
            &FxHashSet::default(),
            None,
            material,
        );
        assert_eq!(coarse.translucent.len(), 5 * 4);
    }
    #[test]
    fn coarse_edge_clips_separate_fine_neighbor_heights() {
        let mut columns = columns();
        for column in &mut columns {
            column.spans = vec![span(0, 16, 1)].into();
        }
        let key = TileKey {
            x: -1,
            z: -1,
            level: 1,
        };
        let mut neighbors: [Vec<EdgeColumn<'_>>; 4] = std::array::from_fn(|_| {
            vec![EdgeColumn {
                start: 0,
                end: 32,
                spans: columns[0].spans.as_slice(),
                unknown: false,
            }]
        });
        // One fine column is lower than both the coarse cell and its sibling.
        // Sampling only the first neighbor would incorrectly hide this wall.
        let low = Column {
            surface: None,
            spans: vec![span(0, 8, 1)].into(),
        };
        neighbors[0] = vec![
            EdgeColumn {
                start: 0,
                end: 1,
                spans: columns[0].spans.as_slice(),
                unknown: false,
            },
            EdgeColumn {
                start: 1,
                end: 2,
                spans: low.spans.as_slice(),
                unknown: false,
            },
            EdgeColumn {
                start: 2,
                end: 32,
                spans: columns[0].spans.as_slice(),
                unknown: false,
            },
        ];
        let columns: Vec<&[Span]> = columns.iter().map(|c| c.spans.as_slice()).collect();
        let mesh = mesh_columns_with_edges::<()>(
            key,
            &columns,
            &FxHashSet::default(),
            None,
            &neighbors,
            &[],
            material,
        );
        let walls: Vec<_> = mesh
            .solid
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|quad| normal(quad).x < 0.0)
            .collect();
        assert_eq!(walls.len(), 1);
        let wall = walls[0];
        assert!(wall.iter().all(|v| v.pos[0] == 0.0
            && (1.0..=2.0).contains(&v.pos[2])
            && (8.0..=16.0).contains(&v.pos[1])));
        assert_eq!(normal(wall).length(), 8.0);
    }
    #[test]
    fn tile_halo_culls_shared_walls_but_keeps_steps_and_gaps() {
        let mut columns = columns();
        for column in &mut columns {
            column.spans = vec![span(0, 16, 1)].into();
        }
        let mut neighbors = columns[..4 * CELLS].to_vec();
        let key = TileKey {
            x: 0,
            z: 0,
            level: 0,
        };
        let covered = FxHashSet::default();
        let mesh = mesh_columns_with_neighbors(key, &columns, &covered, None, &neighbors, material);
        assert_eq!(
            mesh.solid.len(),
            2 * 4,
            "only the top and real bottom remain"
        );
        assert!(
            mesh.solid
                .as_chunks::<4>()
                .0
                .iter()
                .all(|q| normal(q).y != 0.0)
        );

        for column in &mut neighbors[CELLS..2 * CELLS] {
            column.spans = vec![span(0, 8, 1)].into();
        }
        for column in &mut neighbors[..CELLS] {
            column.spans = vec![span(0, 3, 1), span(7, 16, 1)].into();
        }
        let mesh = mesh_columns_with_neighbors(key, &columns, &covered, None, &neighbors, material);
        assert_eq!(mesh.solid.len(), 4 * 4);
        let sides: Vec<_> = mesh
            .solid
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|q| normal(q).y == 0.0)
            .collect();
        assert_eq!(sides.len(), 2);
        for q in sides {
            let min = q.iter().map(|v| v.pos[1]).fold(f32::INFINITY, f32::min);
            let max = q.iter().map(|v| v.pos[1]).fold(f32::NEG_INFINITY, f32::max);
            if normal(q).x > 0.0 {
                assert_eq!((min, max), (8.0, 16.0));
            } else {
                assert!(normal(q).x < 0.0);
                assert_eq!((min, max), (3.0, 7.0));
            }
        }
    }
    #[test]
    fn negative_parent_clips_chunks_without_internal_piece_walls() {
        let mut columns = columns();
        for column in &mut columns {
            column.spans = vec![span(10, 12, 1)].into()
        }
        let key = TileKey {
            x: -1,
            z: -1,
            level: 5,
        };
        let [ox, _, oz] = key.origin();
        let mut covered = FxHashSet::default();
        covered.insert((ox.div_euclid(16), oz.div_euclid(16)));
        let mesh = mesh_columns(
            key,
            &columns,
            &covered,
            Some([ox, oz, ox + 16, oz + 16]),
            material,
        );
        assert!(mesh.solid.as_chunks::<4>().0.iter().all(|q| {
            if normal(q).y == 0.0 {
                return true;
            }
            let center = q
                .iter()
                .map(|v| glam::Vec3::from(v.pos))
                .sum::<glam::Vec3>()
                / 4.0;
            !(center.x < 16.0 && center.z < 16.0)
        }));
        let cuts: Vec<_> = mesh
            .solid
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|q| {
                (q.iter().all(|v| v.pos[0] == 16.0) && normal(q).x < 0.0)
                    || (q.iter().all(|v| v.pos[2] == 16.0) && normal(q).z < 0.0)
            })
            .collect();
        assert_eq!(cuts.len(), 2);
        assert!(
            cuts.iter()
                .all(|q| q.iter().all(|v| (10.0..=12.0).contains(&v.pos[1]))),
            "cut faces keep finite voxel bounds"
        );
    }
}
