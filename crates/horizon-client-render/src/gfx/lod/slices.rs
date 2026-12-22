//! The horizontal tile is still the sole participant in replacement and
//! seam decisions. Its opaque parts have separate bounds, buffer ranges
//! and cull slots. They follow that tile's publication and retirement.
use super::{Bounds, DrawKey, Renderer, SectionMesh, Tile, TileKey, Tiles};
use crate::lod::slices::Grid;

impl DrawKey {
    pub(super) fn is_slice(self) -> bool {
        Grid::is_anchor(self.dy)
    }

    /// A slab-local vertex needs no translation when the matching old slab
    /// moves to a different slot. The new key carries its logical offset.
    pub(super) fn donor(self, shift: i32) -> Option<(Self, i32)> {
        if !self.is_slice() {
            return Some((self, shift));
        }
        let old = Self {
            dy: self.dy.checked_add(shift)?,
            ..self
        };
        old.is_slice().then_some((old, 0))
    }
}

pub(super) enum Coverage {
    Drop,
    Complete,
    Boundary,
}

impl<M> Tiles<M> {
    /// Evaluate the displayed geometry in the *old* window's coordinates.
    /// A slab may be safely inside a grant even when its parent crosses the
    /// boundary. Neither a stale stand-in nor a pending child is eligible.
    pub(super) fn shared_pieces(
        &self,
        allowed: impl Fn(TileKey, [f32; 2]) -> bool,
    ) -> impl Iterator<Item = (DrawKey, &Tile<M>, Coverage)> {
        let stable = |t: &Tile<M>| t.shown.is_some() && t.dying.is_none() && t.previous.is_none();
        self.iter()
            .map(|(&key, tile)| (key.into(), tile))
            .chain(self.slices.iter().map(|(&key, tile)| (key, tile)))
            .map(move |(key, tile)| {
                let y = key.dy as f32;
                let use_piece = if !stable(tile)
                    || (key.is_slice() && !self.get(&key.tile).is_some_and(stable))
                {
                    Coverage::Drop
                } else if allowed(key.tile, [tile.bounds.min.y + y, tile.bounds.max.y + y]) {
                    Coverage::Complete
                } else if allowed(key.tile, [128., 128.]) {
                    // The center row lies in every supported overlap.
                    // This only saves scanning a rejected footprint. No
                    // face is drawn on the strength of this check.
                    Coverage::Boundary
                } else {
                    Coverage::Drop
                };
                (key, tile, use_piece)
            })
    }

    pub(super) fn sync_slices(&mut self, key: TileKey) {
        if self.slices.is_empty() {
            return;
        }
        let Some(parent) = self.get(&key) else { return };
        let state = (parent.shown, parent.dying, parent.alone);
        for dy in self.grid.levels() {
            if let Some(piece) = self.slices.get_mut(&DrawKey { tile: key, dy }) {
                (piece.shown, piece.dying, piece.alone) = state;
            }
        }
    }
}

impl Renderer {
    fn release_slice(&mut self, key: DrawKey) {
        self.lods.forget_reuse(key);
        if let Some(tile) = self.lods.slices.remove(&key) {
            self.lods.invalidate_visible();
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
        }
    }

    pub(super) fn release_slices(&mut self, tile: TileKey) {
        if self.lods.slices.is_empty() && self.lods.retained.is_none() {
            return;
        }
        for dy in self.lods.grid.levels() {
            self.release_slice(DrawKey { tile, dy });
        }
    }

    /// Called after the root upload succeeds. The existing renderer fallback
    /// can still combine the complete mesh if any allocation fails.
    pub(super) fn upload_slices(&mut self, tile: TileKey, mesh: &SectionMesh) -> bool {
        if mesh.far_slices.is_empty() {
            self.release_slices(tile);
            return true;
        }
        // A renderer reset can outlive the worker snapshot. Fall back to
        // the joined upload rather than leave out any unrecognized slice.
        let grid = self.lods.grid;
        if mesh
            .far_slices
            .iter()
            .any(|(dy, _)| !grid.levels().any(|base| base == *dy))
        {
            return false;
        }
        for dy in grid.levels() {
            let key = DrawKey { tile, dy };
            let Some((_, part)) = mesh.far_slices.iter().find(|(base, _)| *base == dy) else {
                self.release_slice(key);
                continue;
            };
            if self.lods.same_active_slice(key, part) {
                continue;
            }
            self.release_slice(key);
            if self.lods.claim(key, part) {
                continue;
            }
            // The worker may have skipped this exact slab, but a new
            // upload, a capture or eviction can beat the result here.
            let materialized = part.far_fallback();
            let part = materialized.as_ref().unwrap_or(part);
            let Some(bounds) = Bounds::mesh(part) else {
                return false;
            };
            let Some(gpu) = self.upload_mesh(part, crate::mesher::TILED_UV_STEPS as u16) else {
                return false;
            };
            self.lods.history.record(key, part);
            let slot = self.allocate_lod_cull_slot();
            self.lods.invalidate_visible();
            self.lods.slices.insert(
                key,
                Tile {
                    gpu_y: 0,
                    mesh: Box::new(gpu),
                    bounds,
                    cull_slot: slot,
                    shown: None,
                    dying: None,
                    alone: false,
                    previous: None,
                },
            );
        }
        self.lods.sync_slices(tile);
        true
    }
}
