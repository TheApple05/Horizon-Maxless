//! Only a fresh authorized sample can request a previous mesh. The index
//! never owns a view, its samplers, resources or GPU allocations. Losing
//! the old scene at any point simply makes the worker build the mesh.
use super::{FxHashMap, FxHashSet, Lod, SectionMesh, Span, TileKey, WorkerContext, mesh};
use crate::mesher::TerrainVertex;
use std::sync::{
    Arc, OnceLock, Weak,
    atomic::{AtomicU64, Ordering},
};

// Avoid retaining large column sets for unusual, highly fragmented tiles.
// The renderer also charges the exact occupied bytes against its scene cap.
pub(super) const MAX_INPUT: usize = 64 << 10;

pub(crate) struct Inputs {
    assets: Weak<crate::assets::Assets>,
    render: Weak<crate::assets::RenderAssets>,
    tables: Weak<crate::mesher::MeshTables>,
    biomes: Weak<crate::biome::Biomes>,
    first: i16,
    cells: Box<[u8]>,
}

impl Inputs {
    fn append(buf: &mut Vec<u8>, column: &[Span], first: i16) -> Option<()> {
        if column.len() > MAX_INPUT / 12 || buf.len() + 2 + 12 * column.len() > MAX_INPUT {
            return None;
        }
        buf.extend((column.len() as u16).to_le_bytes());
        for s in column {
            buf.extend(s.min.checked_sub(first)?.to_le_bytes());
            buf.extend(s.max.checked_sub(first)?.to_le_bytes());
            buf.extend(s.state.0.to_le_bytes());
            buf.extend(s.biome.to_le_bytes());
            buf.extend(s.light.to_le_bytes());
        }
        Some(())
    }

    // An injective description, not a digest. Only Y is relative. Unknown
    // neighbors and a known-empty neighbor have different side geometry.
    fn new(
        key: TileKey,
        columns: &[&[Span]],
        bounds: Option<[i32; 4]>,
        context: &WorkerContext,
        edges: &[Vec<mesh::EdgeColumn<'_>>; 4],
        finer: &[TileKey],
        mesher: &mesh::Mesher,
    ) -> Option<Self> {
        let cuts = mesher.window?;
        if mesher.looks != 0 || mesher.shader_pack || finer.len() > MAX_INPUT / 9 {
            return None;
        }
        let [x, _, z] = key.origin();
        // A near cutout can split a coarse cell. An adjacent near chunk
        // also changes the opaque side seal, even when no cell was cut.
        // A corner alone does not participate in either test.
        if bounds.is_some_and(|[x0, z0, x1, z1]| {
            let (right, south) = (x + key.size(), z + key.size());
            (x < x1 && right > x0 && z <= z1 && south >= z0)
                || (z < z1 && south > z0 && x <= x1 && right >= x0)
        }) {
            return None;
        }
        let first = columns.iter().find_map(|c| c.first())?.min;
        let mut buf = Vec::with_capacity(4096);
        buf.push(u8::from(mesher.cutout_leaves && key.level == 0));
        for cut in [cuts.bottom, cuts.top] {
            buf.extend(
                cut.map_or(i32::MIN, |y| i32::from(y) - i32::from(first))
                    .to_le_bytes(),
            );
        }
        buf.extend((columns.len() as u32).to_le_bytes());
        for column in columns {
            Self::append(&mut buf, column, first)?;
        }
        for side in edges {
            buf.extend((side.len() as u32).to_le_bytes());
            for edge in side {
                buf.extend(edge.start.to_le_bytes());
                buf.extend(edge.end.to_le_bytes());
                buf.push(u8::from(edge.unknown));
                Self::append(&mut buf, edge.spans, first)?;
            }
        }
        if buf.len() + 9 * finer.len() > MAX_INPUT {
            return None;
        }
        for sub in finer {
            buf.extend(sub.x.to_le_bytes());
            buf.extend(sub.z.to_le_bytes());
            buf.push(sub.level);
        }
        Some(Self::encoded(context, first, &buf))
    }

    // Lossless compression keeps more eligible parts under the same cap.
    // Comparing the full encoding including its length is exact.
    pub(super) fn encoded(context: &WorkerContext, first: i16, bytes: &[u8]) -> Self {
        Self {
            assets: Arc::downgrade(&context.assets),
            render: Arc::downgrade(&context.render),
            tables: Arc::downgrade(&context.tables),
            biomes: Arc::downgrade(&context.biomes),
            first,
            cells: lz4_flex::block::compress_prepend_size(bytes).into_boxed_slice(),
        }
    }

    fn unchanged(&self, other: &Self, dy: i32) -> bool {
        i32::from(self.first) + dy == i32::from(other.first)
            && self.assets.ptr_eq(&other.assets)
            && self.render.ptr_eq(&other.render)
            && self.tables.ptr_eq(&other.tables)
            && self.biomes.ptr_eq(&other.biomes)
            && self.cells == other.cells
    }
}

pub(crate) struct Geometry {
    pub(crate) solid: Box<[[u32; 6]]>,
    pub(crate) solid_quads: usize,
    pub(crate) water: Box<[TerrainVertex]>,
    pub(crate) packed: bool,
    pub(crate) inputs: Option<Arc<Inputs>>,
    // A root's inputs describe all its faces. Never let a partial set
    // of bands stand in for a full tile, or extend any band's lifetime.
    pub(crate) pieces: Box<[(i32, Weak<Geometry>)]>,
}

impl Geometry {
    pub(crate) fn input_bytes(inputs: &Option<Arc<Inputs>>) -> usize {
        inputs.as_ref().map_or(0, |p| {
            size_of::<Inputs>() + 2 * size_of::<usize>() + p.cells.len()
        })
    }

    pub(crate) fn solid_words(mesh: &SectionMesh) -> &[[u32; 6]] {
        if mesh.packed_far {
            &mesh.packed
        } else {
            bytemuck::cast_slice(&mesh.solid)
        }
    }

    fn recover(self: &Arc<Self>, proof: &Inputs, dy: i32) -> Option<SectionMesh> {
        if !self.inputs.as_ref()?.unchanged(proof, dy) {
            return None;
        }
        self.relocated(dy)
    }

    pub(crate) fn relocated(self: &Arc<Self>, dy: i32) -> Option<SectionMesh> {
        let mut pieces = Vec::with_capacity(self.pieces.len());
        for (original, part) in &self.pieces {
            let y = original.checked_add(dy)?;
            if !super::slices::Grid::is_anchor(y) {
                return None;
            }
            pieces.push((y, part.upgrade()?));
        }
        // Workers pass through a reference. In the common case no vertex
        // data is copied, re-sorted, re-packed, re-compared or re-uploaded.
        Some(SectionMesh {
            far_match: Some(Box::new(Confirmed {
                prior: self.clone(),
                pieces: pieces.into_boxed_slice(),
                dy,
            })),
            ..Default::default()
        })
    }
}

pub(crate) struct Confirmed {
    pub(crate) prior: Arc<Geometry>,
    pub(crate) pieces: Box<[(i32, Arc<Geometry>)]>,
    pub(crate) dy: i32,
}

impl SectionMesh {
    /// Materialize only if the GPU allocation disappeared in transit,
    /// or a capture started while this result waited for publication.
    pub(crate) fn far_fallback(&self) -> Option<Self> {
        let found = self.far_match.as_ref()?;
        let record = &found.prior;
        let expand = |record: &Geometry| {
            if record.packed {
                super::packed::expand(&record.solid, record.solid_quads)
            } else {
                bytemuck::cast_slice(&record.solid).to_vec()
            }
        };
        let solid = expand(record);
        let mut mesh = Self {
            solid,
            translucent: record.water.to_vec(),
            keep: self.keep,
            far_inputs: self.far_inputs.clone(),
            ..Default::default()
        };
        for v in mesh.solid.iter_mut().chain(&mut mesh.translucent) {
            v.pos[1] += found.dy as f32;
        }
        for (base, part) in &found.pieces {
            mesh.solid.extend(expand(part).into_iter().map(|mut v| {
                v.pos[1] += *base as f32;
                v
            }));
        }
        mesh.rebuild_far_layers();
        mesh.sort_solid_for_lod();
        super::packed::lay_out(&mut mesh);
        Some(mesh)
    }
}

pub(crate) type Index = FxHashMap<(TileKey, i32), (Weak<Geometry>, i32)>;

#[derive(Default)]
pub(super) struct Previous {
    tiles: OnceLock<Index>,
    pub(super) grid: OnceLock<super::slices::Grid>,
    meshes: AtomicU64,
    reused: AtomicU64,
    parts: AtomicU64,
}

impl Previous {
    #[cfg(test)]
    pub(super) fn set_test_entry(&self, key: TileKey, geometry: &Arc<Geometry>, dy: i32) {
        assert!(
            self.tiles
                .set(
                    [((key, 0), (Arc::downgrade(geometry), dy))]
                        .into_iter()
                        .collect()
                )
                .is_ok()
        );
    }

    pub(super) fn work(&self) -> (u64, u64) {
        (
            self.meshes.load(Ordering::Relaxed),
            self.reused.load(Ordering::Relaxed),
        )
    }

    pub(super) fn recover_part(
        &self,
        key: TileKey,
        base: i32,
        inputs: &Inputs,
    ) -> Option<SectionMesh> {
        let (old, dy) = self.tiles.get()?.get(&(key, 0))?;
        let root = old.upgrade()?;
        let (_, part) = root
            .pieces
            .iter()
            .find(|(y, _)| y.checked_add(*dy) == Some(base))?;
        let part = part.upgrade()?;
        if !part.water.is_empty() || !part.pieces.is_empty() {
            return None;
        }
        // Opaque parts are expressed in their slab's local coordinates.
        let mesh = part.recover(inputs, 0)?;
        self.parts.fetch_add(1, Ordering::Relaxed);
        Some(mesh)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build(
        &self,
        mesher: &mut mesh::Mesher,
        key: TileKey,
        band: i32,
        columns: &[&[Span]],
        covered: &FxHashSet<(i32, i32)>,
        bounds: Option<[i32; 4]>,
        context: &WorkerContext,
        edges: &[Vec<mesh::EdgeColumn<'_>>; 4],
        finer: &[TileKey],
    ) -> SectionMesh {
        if mesher.window.is_none() {
            return mesher.mesh(key, columns, covered, bounds, context, edges, finer);
        }
        let proof = if !covered.is_empty() && bounds.is_none() {
            None
        } else {
            Inputs::new(key, columns, bounds, context, edges, finer, mesher).map(Arc::new)
        };
        let mut result = if let Some(inputs) = &proof
            && let Some((entry, dy)) = self.tiles.get().and_then(|index| index.get(&(key, band)))
            && let Some(geometry) = entry.upgrade()
            && let Some(mesh) = geometry.recover(inputs, *dy)
        {
            self.reused.fetch_add(1, Ordering::Relaxed);
            mesh
        } else {
            self.meshes.fetch_add(1, Ordering::Relaxed);
            // Only unclipped main-window tiles with complete fixed assets
            // can be split. Adjacent bands have their own placement.
            let parts = (band == 0 && finer.is_empty() && proof.is_some()).then_some(self);
            mesher.mesh_with_parts(key, columns, covered, bounds, context, edges, finer, parts)
        };
        result.far_inputs = proof;
        result
    }
}

impl Lod {
    pub(crate) fn seed_previous_tiles(&self, grid: super::slices::Grid, tiles: Index) {
        let _ = self.shared.previous.grid.set(grid);
        let _ = self.shared.previous.tiles.set(tiles);
    }

    /// Worker results per active view, including intermediate refinements.
    pub fn window_parts_reused(&self) -> u64 {
        self.shared.previous.parts.load(Ordering::Relaxed)
    }

    pub fn window_mesh_work(&self) -> (u64, u64) {
        self.shared.previous.work()
    }
}
