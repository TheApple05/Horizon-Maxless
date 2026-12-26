//! A GPU allocation can outlive a sampling frame. Compare the actual final
//! vertex streams, including cutouts, lighting, atlas and liquid geometry.
//! A cache miss costs an ordinary upload. No hash is used to approve a hit.
use super::{DrawKey, FxHashMap, Renderer, SectionMesh, Tile, Tiles};
use crate::lod::reuse::{Geometry, Solid};
use crate::mesher::TerrainVertex;
use std::{
    sync::{Arc, Weak},
    time::Instant,
};

const MAX_BYTES: usize = 48 * 1024 * 1024;
const MAX_ENTRIES: usize = 8192;

impl Geometry {
    fn supported(mesh: &SectionMesh) -> bool {
        (!mesh.solid.is_empty() || !mesh.translucent.is_empty())
            && mesh.solid_sources.is_empty()
            && mesh.translucent_sources.is_empty()
            && mesh.solid_looks.is_empty()
            && mesh.translucent_looks.is_empty()
            && mesh.meshlets.is_empty()
    }

    fn bytes(&self) -> usize {
        self.solid.bytes()
            + self.water.len() * size_of::<TerrainVertex>()
            + Self::input_bytes(&self.inputs)
            + std::mem::size_of_val(&*self.pieces)
            + size_of::<Self>()
            + 2 * size_of::<usize>()
    }

    fn matches(self: &Arc<Self>, mesh: &SectionMesh, dy: i32) -> bool {
        self.pieces.is_empty() && mesh.far_slices.is_empty() && self.matches_body(mesh, dy)
    }

    fn matches_body(self: &Arc<Self>, mesh: &SectionMesh, dy: i32) -> bool {
        if let Some(found) = &mesh.far_match {
            return found.dy == dy && Arc::ptr_eq(self, &found.prior);
        }
        fn same(a: &[TerrainVertex], b: &[TerrainVertex], dy: i32) -> bool {
            a.len() == b.len()
                && a.iter().zip(b).all(|(old, new)| {
                    old.pos[0] == new.pos[0]
                        && old.pos[2] == new.pos[2]
                        && old.pos[1] + dy as f32 == new.pos[1]
                        && old.uv == new.uv
                        && old.layer == new.layer
                        && old.light == new.light
                        && old.color == new.color
                })
        }
        self.packed == mesh.packed_far
            && Self::supported(mesh)
            && self.solid_quads * 4 == mesh.solid.len()
            && same(&self.water, &mesh.translucent, dy)
            && if self.packed {
                crate::lod::packed::translated(
                    &self.solid.read(),
                    &mesh.packed,
                    self.solid_quads,
                    dy,
                )
            } else {
                same(bytemuck::cast_slice(&self.solid.read()), &mesh.solid, dy)
            }
    }
}

#[derive(Default)]
pub(super) struct History {
    enabled: bool,
    records: FxHashMap<DrawKey, Arc<Geometry>>,
    bytes: usize,
    pub(super) reused: u64,
    pub(super) quads: u64,
    pub(super) slices: u64,
    pub(super) slice_quads: u64,
    uploaded: u64,
}

impl History {
    #[cfg(test)]
    pub(super) fn relocated(&self, key: DrawKey, dy: i32) -> Option<SectionMesh> {
        self.records.get(&key)?.relocated(dy)
    }

    #[cfg(test)]
    pub(super) fn enable(&mut self) {
        self.enabled = true;
    }
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }
    pub(super) fn heap_bytes(&self) -> usize {
        self.bytes + self.records.capacity() * (size_of::<(DrawKey, Arc<Geometry>)>() + 1)
    }

    pub(super) fn forget(&mut self, key: DrawKey) {
        if let Some(old) = self.records.remove(&key) {
            self.bytes -= old.bytes();
        }
    }

    pub(super) fn forget_vertical(&mut self) {
        self.records.retain(|key, _| key.dy == 0 || key.is_slice());
        self.bytes = self.records.values().map(|g| g.bytes()).sum();
    }

    pub(super) fn record(&mut self, key: DrawKey, mesh: &SectionMesh) {
        self.record_parts(key, mesh, Box::default());
    }

    fn record_parts(
        &mut self,
        key: DrawKey,
        mesh: &SectionMesh,
        pieces: Box<[(i32, Weak<Geometry>)]>,
    ) {
        if !self.enabled {
            return;
        }
        self.uploaded += 1;
        self.forget(key);
        if self.records.len() >= MAX_ENTRIES
            || !Geometry::supported(mesh)
            || pieces.len() != mesh.far_slices.len()
        {
            return;
        }
        let words = Geometry::solid_words(mesh);
        let overhead = mesh.translucent.len() * size_of::<TerrainVertex>()
            + Geometry::input_bytes(&mesh.far_inputs)
            + std::mem::size_of_val(&*pieces)
            + size_of::<Geometry>()
            + 2 * size_of::<usize>();
        let bytes = std::mem::size_of_val(words);
        if self.bytes + overhead > MAX_BYTES
            || (!Solid::COMPRESS.contains(&bytes) && self.bytes + overhead + bytes > MAX_BYTES)
        {
            return;
        }
        let solid = mesh.far_solid_copy();
        let bytes = solid.bytes() + overhead;
        if self.bytes + bytes <= MAX_BYTES {
            self.bytes += bytes;
            self.records.insert(
                key,
                Arc::new(Geometry {
                    solid,
                    solid_quads: mesh.solid.len() / 4,
                    water: mesh.translucent.clone().into_boxed_slice(),
                    packed: mesh.packed_far,
                    inputs: mesh.far_inputs.clone(),
                    pieces,
                }),
            );
        }
    }

    /// Build a temporary subset only for a shared cut through the middle
    /// of one upload. Its source may already have moved on an earlier hop.
    /// Never transfer its old proof to a mesh that lost even one face.
    pub(super) fn clipped(
        &self,
        key: DrawKey,
        offset: i32,
        remaining: &mut usize,
        allowed: impl Fn([f32; 2]) -> bool,
    ) -> Option<SectionMesh> {
        let record = self.records.get(&key)?;
        let count = record.solid_quads + record.water.len() / 4;
        *remaining = remaining.checked_sub(count)?;
        let mut mesh = SectionMesh::default();
        let y = (key.dy + offset) as f32;
        let copy = |vertices: &[TerrainVertex], out: &mut Vec<TerrainVertex>| {
            for quad in vertices.chunks_exact(4) {
                let mut low = f32::INFINITY;
                let mut high = f32::NEG_INFINITY;
                for vertex in quad {
                    let at = vertex.pos[1] + y;
                    if !at.is_finite() {
                        return None;
                    }
                    low = low.min(at);
                    high = high.max(at);
                }
                let pad = SectionMesh::BOUNDS_PAD;
                if allowed([low - pad, high + pad]) {
                    out.extend_from_slice(quad);
                }
            }
            Some(())
        };
        if record.packed {
            let solid = crate::lod::packed::expand(&record.solid.read(), record.solid_quads);
            copy(&solid, &mut mesh.solid)?;
        } else {
            copy(bytemuck::cast_slice(&record.solid.read()), &mut mesh.solid)?;
        }
        copy(&record.water, &mut mesh.translucent)?;
        if mesh.solid.is_empty() && mesh.translucent.is_empty() {
            return None;
        }
        mesh.rebuild_far_layers();
        mesh.sort_solid_for_lod();
        let [low, high] = mesh.bounds?;
        if !allowed([low.y + y, high.y + y]) {
            return None;
        }
        crate::lod::packed::lay_out(&mut mesh);
        Some(mesh)
    }

    pub(super) fn count_temporary_uploads(&mut self, count: u64) {
        self.uploaded += count;
    }

    pub(super) fn next(&self) -> Self {
        Self {
            enabled: self.enabled,
            reused: self.reused,
            quads: self.quads,
            slices: self.slices,
            slice_quads: self.slice_quads,
            uploaded: self.uploaded,
            ..Default::default()
        }
    }
}

impl<M> Tiles<M> {
    /// Called only after every part of this upload succeeds. Some of
    /// its bands may still be borrowed from the retained scene.
    pub(super) fn record_root(&mut self, key: DrawKey, mesh: &SectionMesh) {
        if !self.history.enabled || mesh.far_slices.is_empty() {
            self.history.record(key, mesh);
            return;
        }
        let pieces = mesh
            .far_slices
            .iter()
            .filter_map(|(dy, _)| {
                let band = DrawKey { dy: *dy, ..key };
                let slot = self.history.records.get(&band).or_else(|| {
                    let old = self.retained.as_ref()?;
                    if !old.confirmed.contains(&band) {
                        return None;
                    }
                    old.scene.history.records.get(&band.donor(old.shift)?.0)
                })?;
                Some((*dy, Arc::downgrade(slot)))
            })
            .collect();
        self.history.record_parts(key, mesh, pieces);
    }

    // A staged replacement has its own tracker entry. Keeping that same
    // allocation must not make it visible early. A donor on the other
    // hand must already be fully presented, even on a zero-delta return.
    fn matching_tile(&self, key: DrawKey, donor_shift: Option<i32>, mesh: &SectionMesh) -> bool {
        let Some(record) = self.history.records.get(&key) else {
            return false;
        };
        let Some(tile) = self.get_active(&key) else {
            return false;
        };
        let shift = donor_shift.unwrap_or_default();
        let delta = tile.gpu_y - shift;
        if (donor_shift.is_some() && tile.shown.is_none())
            || tile.previous.is_some()
            || tile.dying.is_some()
            || !record.matches_body(mesh, delta)
        {
            return false;
        }
        let current = |dy: i32| {
            let band = DrawKey {
                dy: dy.checked_add(shift)?,
                ..key
            };
            // record_root can reference a slab that has been confirmed
            // for this replacement but is still drawn by the old scene.
            let borrowed = donor_shift.is_none() && !self.slices.contains_key(&band);
            let (owner, slot) = if borrowed {
                let old = self.retained.as_ref()?;
                if !old.visible || !old.confirmed.contains(&band) {
                    return None;
                }
                (&old.scene, band.donor(old.shift)?.0)
            } else {
                (self, band)
            };
            let piece = owner.slices.get(&slot)?;
            if ((donor_shift.is_some() || borrowed) && piece.shown.is_none())
                || piece.previous.is_some()
                || piece.dying.is_some()
                || piece.gpu_y != 0
            {
                return None;
            }
            owner.history.records.get(&slot)
        };
        if let Some(proof) = &mesh.far_match {
            return mesh.far_slices.is_empty()
                && proof.pieces.len() == record.pieces.len()
                && proof.pieces.iter().all(|(dy, expected)| {
                    current(*dy).is_some_and(|actual| Arc::ptr_eq(expected, actual))
                });
        }
        // A changed input can regenerate the exact same output. Check the
        // slab-local faces, not just the primary stream, and require the
        // original set at the translated heights. Relocation of the root
        // alone is insufficient even when all its water is unchanged.
        mesh.far_slices.len() == record.pieces.len()
            && mesh.far_slices.iter().zip(&record.pieces).all(
                |((dy, part), (initial, expected))| {
                    initial.checked_add(delta) == Some(*dy)
                        && current(*dy).is_some_and(|actual| {
                            std::ptr::eq(expected.as_ptr(), Arc::as_ptr(actual))
                                && actual.matches(part, 0)
                        })
                },
            )
    }

    /// Several jobs may refine the new mesh while the old view is still
    /// the presented one. Look in the working set, not the visible set.
    pub(super) fn same_active_slice(&self, key: DrawKey, mesh: &SectionMesh) -> bool {
        self.slices
            .get(&key)
            .is_some_and(|tile| tile.dying.is_none())
            && self
                .history
                .records
                .get(&key)
                .is_some_and(|record| record.matches(mesh, 0))
    }

    /// A neighbour notification or new cutout can leave every vertex of
    /// this tile unchanged. Preserve the translated allocation even after
    /// a crossing. Only consult the current working set here. A borrowed
    /// tile must continue through the ordinary confirmation path.
    pub(super) fn already_drawn(&self, key: DrawKey, mesh: &SectionMesh) -> bool {
        self.history.enabled
            && !self
                .retained
                .as_ref()
                .is_some_and(|old| old.confirmed.contains(&key))
            && self.matching_tile(key, None, mesh)
    }

    /// Move, never alias, the allocation and its cull slot. Reinsert so
    /// cell bounds include the same translation as the individual tile.
    pub(super) fn transfer(&mut self, from: &mut Tiles<M>, key: DrawKey, shift: i32) {
        let Some((source, shift)) = key.donor(shift) else {
            return;
        };
        let tile = if key.dy == 0 {
            from.remove(&source.tile)
        } else if key.is_slice() {
            from.slices.remove(&source)
        } else {
            from.vertical.remove(&source)
        };
        let Some(mut tile) = tile else { return };
        self.invalidate_visible();
        tile.gpu_y -= shift;
        tile.bounds.min.y -= shift as f32;
        tile.bounds.max.y -= shift as f32;
        if let Some(record) = from.history.records.remove(&source) {
            let bytes = record.bytes();
            from.history.bytes -= bytes;
            self.history.reused += 1;
            self.history.quads += (record.solid_quads + record.water.len() / 4) as u64;
            if key.is_slice() {
                self.history.slices += 1;
                self.history.slice_quads += record.solid_quads as u64;
            }
            if self.history.enabled
                && self.history.bytes + bytes <= MAX_BYTES
                && self.history.records.len() < MAX_ENTRIES
            {
                self.history.bytes += bytes;
                self.history.records.insert(key, record);
            }
        }
        if key.dy == 0 {
            debug_assert!(self.get(&key.tile).is_none());
            self.insert(key.tile, tile);
            self.sync_slices(key.tile);
        } else if key.is_slice() {
            debug_assert!(!self.slices.contains_key(&key));
            self.slices.insert(key, tile);
            self.sync_slices(key.tile);
        } else {
            debug_assert!(!self.vertical.contains_key(&key));
            self.vertical.insert(key, tile);
        }
    }

    pub(super) fn forget_reuse(&mut self, key: DrawKey) {
        self.history.forget(key);
        if let Some(old) = &mut self.retained {
            old.confirmed.remove(&key);
        }
    }

    pub(super) fn claim(&mut self, key: DrawKey, mesh: &SectionMesh) -> bool {
        let Some(old) = &mut self.retained else {
            return false;
        };
        old.regions.admit(key.tile);
        old.confirmed.remove(&key);
        let Some((source, translation)) = key.donor(old.shift) else {
            return false;
        };
        if !old.scene.matching_tile(source, Some(translation), mesh) {
            return false;
        }
        // A full match includes every slab. Either all are still available
        // and move together, or the caller renders a complete fallback.
        let bands = mesh
            .far_match
            .iter()
            .flat_map(|proof| {
                proof
                    .pieces
                    .iter()
                    .map(|(dy, _)| DrawKey { dy: *dy, ..key })
            })
            .chain(
                mesh.far_slices
                    .iter()
                    .map(|(dy, _)| DrawKey { dy: *dy, ..key }),
            );
        if old.visible {
            // Until the single scene switch the old view still draws it.
            old.confirmed.insert(key);
            old.confirmed.extend(bands);
        } else {
            // The old viewer has no display grant. Only an authorized
            // replacement can bring this allocation back into the draw set.
            let mut old = self.retained.take().unwrap();
            self.transfer(&mut old.scene, key, old.shift);
            for part in bands {
                self.transfer(&mut old.scene, part, old.shift);
            }
            self.retained = Some(old);
        }
        true
    }
}

impl<M> Tile<M> {
    pub(in crate::gfx) fn gpu_y(&self) -> i32 {
        self.previous.as_ref().map_or(self.gpu_y, |p| p.gpu_y)
    }
}

impl Renderer {
    pub fn seed_window_meshes(&self, lod: &crate::lod::Lod) {
        let Some(old) = &self.lods.retained else {
            lod.seed_previous_tiles(self.lods.grid, Default::default());
            return;
        };
        let eligible = old
            .scene
            .history
            .records
            .iter()
            .filter_map(|(&key, geometry)| {
                // A slab is addressed through the root that owns it.
                if key.is_slice() {
                    return None;
                }
                geometry.inputs.as_ref()?;
                let tile = old.scene.get_drawn(&key)?;
                (tile.shown.is_some() && tile.dying.is_none() && tile.previous.is_none()).then(
                    || {
                        (
                            (key.tile, key.dy),
                            (Arc::downgrade(geometry), tile.gpu_y - old.shift),
                        )
                    },
                )
            });
        lod.seed_previous_tiles(self.lods.grid, eligible.collect());
    }

    pub fn track_vertical_lods(&mut self, enabled: bool) {
        if enabled {
            self.lods.history.enabled = true;
        } else if self.lods.history.enabled {
            self.lods.history = History::default();
        }
        if self
            .lods
            .retained
            .as_ref()
            .is_some_and(|old| !old.visible && old.expired(Instant::now()))
        {
            self.release_lod_handoff();
        }
    }

    pub fn lod_residency(&self) -> (u64, u64, u64, u64, u64, usize) {
        let h = &self.lods.history;
        (
            h.reused,
            h.quads,
            h.slices,
            h.slice_quads,
            h.uploaded,
            h.heap_bytes()
                + self
                    .lods
                    .retained
                    .as_ref()
                    .map_or(0, |old| old.scene.history.heap_bytes()),
        )
    }
}
