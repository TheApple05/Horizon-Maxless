//! Private, full-stride rollover. The old and arriving scenes use the
//! same slab anchors. Change only vertex origins and culling bounds, never
//! re-upload an old mesh or alias its occlusion slot.
use super::super::{Tile, TileKey};
use super::{DrawKey, FxHashSet, Instant, Retained, Tiles};

impl<M> Retained<M> {
    pub(super) fn can_bridge(&self, delta: i32, center: (i32, i32), now: Instant) -> bool {
        self.visible
            && !self.shared
            && delta.unsigned_abs() == 128
            && self.shift % delta == 0
            && self.shift.signum() == delta.signum()
            && (self.travel == 3 * delta
                || (self.regions.mixed() && (self.travel == delta || self.travel == 2 * delta)))
            && self.valid(center, now)
    }
}

impl<M> Tiles<M> {
    pub(super) fn resolve_confirmed(&mut self, previous: &mut Retained<M>) {
        for key in previous.confirmed.drain() {
            self.transfer(&mut previous.scene, key, previous.shift);
        }
    }

    fn put_piece(&mut self, key: DrawKey, tile: Tile<M>) {
        debug_assert!(self.get_active(&key).is_none());
        if key.dy == 0 {
            self.insert(key.tile, tile);
        } else if key.is_slice() {
            self.slices.insert(key, tile);
        } else {
            self.vertical.insert(key, tile);
        }
    }

    pub(super) fn bridge(
        &mut self,
        previous: &mut Retained<M>,
        discarded: &mut Vec<Tile<M>>,
    ) -> FxHashSet<TileKey> {
        let groups = &previous.regions;
        let mut blocked = FxHashSet::default();
        let rollover = previous.travel.unsigned_abs() == 384;
        if rollover {
            for &key in &previous.inherited {
                blocked.insert(groups.group(key));
            }
        }
        // Published groups (including authoritative air) must not regress.
        // Use the new scene wherever there is no actual old coverage.
        let mut keep = FxHashSet::default();
        for (key, tile) in previous.scene.active_tiles() {
            if tile.shown.is_some() && tile.dying.is_none() && !groups.showing(key.tile) {
                let region = groups.group(key.tile);
                if !blocked.contains(&region) {
                    keep.insert(region);
                }
            }
        }
        let carried = |key: DrawKey| keep.contains(&groups.group(key.tile));
        // Do not pull confirmed pieces out of a group we are preserving.
        for key in previous.confirmed.drain() {
            if !carried(key) {
                self.transfer(&mut previous.scene, key, previous.shift);
            }
        }
        let mut staged = std::mem::take(self);
        self.grid = staged.grid;
        self.history = std::mem::take(&mut staged.history);
        for (key, tile) in staged.into_active() {
            if carried(key) {
                self.history.forget(key);
                discarded.push(tile);
            } else {
                self.put_piece(key, tile);
            }
        }
        let mut inherited = FxHashSet::default();
        for (key, mut tile) in std::mem::take(&mut previous.scene).into_active() {
            if !carried(key) || (tile.alone && tile.dying.is_some()) {
                discarded.push(tile);
                continue;
            }
            if rollover || previous.inherited.contains(&key.tile) {
                inherited.insert(key.tile);
            }
            // The old proof is scoped to its original window. A later
            // upload must validate geometry anew, including every slice.
            self.history.forget(key);
            let dy = previous.shift;
            tile.gpu_y -= dy;
            tile.bounds.min.y -= dy as f32;
            tile.bounds.max.y -= dy as f32;
            if let Some(p) = tile.previous.as_mut() {
                p.gpu_y -= dy;
                p.bounds.min.y -= dy as f32;
                p.bounds.max.y -= dy as f32;
            }
            self.put_piece(key, tile);
        }
        inherited
    }
}
