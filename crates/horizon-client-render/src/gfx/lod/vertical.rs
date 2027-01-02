//! Preview tiles from the two nearest 640-block windows in either direction.
//! Vertices, side bounds and packed records stay in the donor's coordinates.
//! Only the draw origin moves, before camera subtraction and frustum testing.
use super::{Bounds, DrawKey, FADE, Instant, MAX_LEVEL, Renderer, SectionMesh, Tile, TileKey};

impl DrawKey {
    /// Validate before shifting by a level or computing the origin. A replay
    /// may also address the ordinary layer, which uses the same tile format.
    pub(in crate::gfx) fn checked(tile: TileKey, dy: i32) -> Option<Self> {
        if tile.level > MAX_LEVEL || !matches!(dy, -1280 | -640 | 0 | 640 | 1280) {
            return None;
        }
        for axis in [tile.x, tile.z] {
            axis.checked_mul(tile.size())?.checked_add(tile.size())?;
        }
        Some(Self {
            tile,
            dy,
            incoming: false,
            section: false,
            carried: false,
        })
    }

    fn vertical(tile: TileKey, dy: i32) -> Option<Self> {
        Self::checked(tile, dy).filter(|key| key.dy != 0)
    }
}

impl<M> Tile<M> {
    pub(super) fn vertical(mesh: M, bounds: Bounds, cull_slot: u32, now: Instant) -> Self {
        Self::vertical_resident(Box::new(mesh), bounds, cull_slot, now)
    }

    pub(super) fn vertical_resident(
        mesh: Box<M>,
        bounds: Bounds,
        cull_slot: u32,
        now: Instant,
    ) -> Self {
        Self {
            mesh,
            bounds,
            translucent_y: None,
            // No base tile or full-detail section can stand in for this
            // height. Show it immediately without waiting for their batch.
            shown: Some(now.checked_sub(FADE).unwrap_or(now)),
            dying: None,
            alone: false,
            previous: None,
            cull_slot,
        }
    }
}

impl Renderer {
    /// Upload a distant tile translated by ±640 or ±1280 blocks. The caller
    /// bounds the grid and removes obsolete donors on a change of window.
    /// An empty mesh removes its old tile. Invalid addresses are ignored.
    pub fn upload_vertical_lod(&mut self, key: TileKey, dy: i32, mesh: &SectionMesh) {
        self.try_upload_vertical_lod(key, dy, mesh);
    }

    /// A failed allocation cannot count as coverage or retire a visible donor.
    pub(crate) fn try_upload_vertical_lod(
        &mut self,
        key: TileKey,
        dy: i32,
        mesh: &SectionMesh,
    ) -> bool {
        let Some(draw) = DrawKey::vertical(key, dy) else {
            return false;
        };
        let bounds =
            Bounds::mesh(mesh).filter(|_| mesh.solid.len() >= 4 || mesh.translucent.len() >= 4);
        let Some(bounds) = bounds else {
            if mesh.solid.is_empty() && mesh.translucent.is_empty() {
                self.release_vertical_lod(draw);
                return true;
            }
            return false;
        };
        let now = Instant::now();
        self.shrink_gate.wait(now, super::super::SHRINK_SETTLE);
        let uv_steps = crate::mesher::TILED_UV_STEPS as u16;
        let (gpu, slot) = if let Some(old) = self.lods.vertical.swap_remove(&draw) {
            if !self.prepare_replacement(&old.mesh, mesh) {
                self.lods.vertical.insert(draw, old);
                return false;
            }
            let slot = old.cull_slot;
            self.release_tile(old);
            let gpu = self
                .upload_mesh(mesh, uv_steps)
                .expect("prepared vertical LOD replacement");
            (gpu, slot)
        } else {
            let Some(gpu) = self.upload_mesh(mesh, uv_steps) else {
                return false;
            };
            (gpu, self.allocate_lod_cull_slot())
        };
        if let Some(copies) = &mut self.capture_copies {
            copies.tile(draw, mesh);
        }
        let mut tile = Tile::vertical(gpu, bounds, slot, now);
        tile.translucent_y = super::translucent_y(mesh);
        if let Some(old) = &self.lods.retained
            && old.preview(draw)
        {
            // The original view remains solid under this tile. Start its
            // own fade now even if the next quadtree is still incomplete.
            tile.shown = Some(now);
        }
        self.lods.vertical.insert(draw, tile);
        true
    }

    fn release_vertical_lod(&mut self, draw: DrawKey) {
        if let Some(tile) = self.lods.vertical.swap_remove(&draw) {
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
            if let Some(copies) = &mut self.capture_copies {
                copies.forget_tile(draw);
            }
        }
    }

    /// Release only this translated donor. A zero offset never removes a
    /// tile managed by the ordinary horizontal plan.
    pub fn remove_vertical_lod(&mut self, key: TileKey, dy: i32) {
        if let Some(draw) = DrawKey::vertical(key, dy) {
            self.release_vertical_lod(draw);
        }
    }

    /// Release all translated donors, preserving the active window's tiles.
    pub fn clear_vertical_lods(&mut self) {
        self.clear_distant_islands();
        self.release_lod_handoff();
        if self.lods.vertical.is_empty() {
            return;
        }
        if let Some(copies) = &mut self.capture_copies {
            copies.clear_vertical_tiles();
        }
        for tile in std::mem::take(&mut self.lods.vertical).into_values() {
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
        }
    }

    /// Resident translated tiles and quads, including those outside the frustum.
    pub fn vertical_lod_stats(&self) -> (usize, usize) {
        let tiles = &self.lods.vertical;
        let quads = tiles
            .values()
            .map(|tile| tile.mesh.solid as usize + tile.mesh.translucent as usize)
            .sum();
        (tiles.len(), quads)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DVec3, Frustum, LodTracker, ShadowCull, Tiles, Vec3, instance};
    use super::*;

    const COLUMN: TileKey = TileKey {
        x: -3,
        z: 4,
        level: 1,
    };

    fn donor(slot: u32, min_y: f32, now: Instant) -> Tile<u32> {
        Tile::vertical(
            slot,
            Bounds {
                min: Vec3::new(0.0, min_y, 0.0),
                max: Vec3::new(32.0, min_y + 8.0, 32.0),
            },
            slot,
            now,
        )
    }

    #[test]
    fn maxless_vertical_lods_look_straight_up_and_down_over_full_detail() {
        let now = Instant::now() + FADE;
        let camera = DVec3::new(-80.0, 128.0, 144.0);
        let mut tiles = Tiles::default();
        let above = DrawKey::vertical(COLUMN, 640).unwrap();
        let below = DrawKey::vertical(COLUMN, -640).unwrap();
        tiles.vertical.insert(above, donor(1, -152.0, now));
        tiles.vertical.insert(below, donor(2, 400.0, now));
        assert!(tiles.base_is_empty());
        assert!(!tiles.is_empty());
        assert!(!LodTracker::default().waiting_for_batch(&tiles));

        // The X/Z center of both meshes is the camera's. At distance 24
        // chunks, each mesh spans 360..368 blocks in its own direction.
        for (pitch, expected, y, min_y) in
            [(-90.0, above, 512.0, 360.0), (90.0, below, -768.0, -368.0)]
        {
            let view = Frustum {
                planes: crate::gfx::frustum(
                    crate::gfx::world_projection(70.0, 16.0 / 9.0, 1536.0)
                        * crate::camera::view_matrix(0.0, pitch),
                ),
                warp: None,
            };
            let mut visible = Vec::new();
            tiles.visible(camera, &view, now, &mut visible);
            assert_eq!(visible.len(), 1);
            let v = &visible[0];
            assert_eq!(v.key, expected);
            assert_eq!(v.origin, [-16.0, y, -16.0]);
            assert_eq!(f64::from_bits(v.distance), 364.0 * 364.0);
            assert_eq!(v.fade, 0);
            // As in the occlusion shader, add the origin exactly once.
            let origin = instance(v.origin, v.fade);
            let [lo, hi] = tiles[&v.key].cull_bounds(v.fade).unwrap();
            assert_eq!(
                [lo[1] + origin[1], hi[1] + origin[1]],
                [min_y - 1.0, min_y + 9.0]
            );
            let light = ShadowCull {
                light: view,
                casters: None,
                reach: Some(384.0),
            };
            let cast: Vec<_> = tiles
                .draw_tiles()
                .filter_map(|(key, tile)| tile.shadow_caster(key, camera, &light, now))
                .collect();
            assert_eq!(cast.len(), 1);
            assert_eq!((cast[0].key, cast[0].origin), (v.key, v.origin));
        }
    }

    #[test]
    fn maxless_vertical_lods_share_arenas_but_never_replace_the_base_tile() {
        let now = Instant::now() + FADE;
        let mut tracker = LodTracker::default();
        let mut tiles = Tiles::default();
        let mut base = donor(0, 0.0, now);
        base.shown = None;
        tiles.insert(COLUMN, base);
        tracker.record_uploaded(COLUMN, false, false);
        assert!(tracker.waiting_for_batch(&tiles));

        for (i, dy) in [-1280, -640, 640, 1280].into_iter().enumerate() {
            let key = DrawKey::vertical(COLUMN, dy).unwrap();
            tiles.vertical.insert(key, donor(i as u32 + 1, 0.0, now));
            assert_eq!(key.origin(), [-96, dy, 128]);
            assert_eq!(tiles[&key].cull_slot, i as u32 + 1);
        }
        assert!(!tracker.waiting_for_batch(&tiles));
        let mut visible = Vec::new();
        let view = Frustum::boxed(Vec3::splat(-1500.0), Vec3::splat(1500.0));
        tiles.visible(DVec3::ZERO, &view, now, &mut visible);
        assert_eq!(visible.len(), 4);
        assert!(visible.iter().all(|v| v.key.dy != 0));
        assert_eq!(tiles.values().count(), 5);
        assert_eq!(tiles.values_mut().count(), 5);
        let key = DrawKey::vertical(COLUMN, -640).unwrap();
        *tiles.get_drawn_mut(&key).unwrap().mesh = 12;
        assert_eq!(*tiles.vertical.swap_remove(&key).unwrap().mesh, 12);
        visible.clear();
        tiles.visible(DVec3::ZERO, &view, now, &mut visible);
        assert_eq!(visible.len(), 3);
        for v in &visible {
            assert_eq!(tiles.visible_tile(v).cull_slot, tiles[&v.key].cull_slot);
        }
        assert_eq!(*tiles[&DrawKey::from(COLUMN)].mesh, 0);
        assert_eq!(*tiles.remove(&COLUMN).unwrap().mesh, 0);
        let mut released: Vec<_> = tiles.into_tiles().map(|tile| tile.cull_slot).collect();
        released.sort_unstable();
        assert_eq!(released, [1, 3, 4]);
    }

    #[test]
    fn maxless_vertical_lods_sort_water_from_the_translated_viewpoint() {
        use crate::gfx::translucency::{SortState, Sorter};

        let camera = [-80.0, 128.0, 144.0];
        let mut sorter = Sorter::default();
        let mut tiles = Tiles::default();
        let now = Instant::now() + FADE;
        let bounds = Bounds {
            min: Vec3::new(0.0, 64.0, 0.0),
            max: Vec3::new(32.0, 72.0, 32.0),
        };
        for (dy, slot) in [(640, 1), (-640, 2)] {
            let key = DrawKey::vertical(COLUMN, dy).unwrap();
            let water = SortState::new(vec![[16.0, 64.0, 16.0], [16.0, 72.0, 16.0]]);
            tiles
                .vertical
                .insert(key, Tile::vertical(water, bounds, slot, now));
        }
        // Two identical local pools. Looking up draws the upper face first,
        // looking down draws the lower one first, with independent sort state.
        for (dy, first) in [(640, 4), (-640, 0)] {
            let key = DrawKey::vertical(COLUMN, dy).unwrap();
            let tile = tiles.get_drawn_mut(&key).unwrap();
            let indices = tile
                .mesh
                .update_lod(camera, key.origin(), &mut sorter)
                .unwrap();
            assert_eq!(indices[0], first);
        }
    }

    #[test]
    fn maxless_vertical_lods_reject_invalid_offsets_and_overflowing_origins() {
        for dy in [0, 1, -1, 639, -641, 1920, i32::MIN, i32::MAX] {
            assert!(DrawKey::vertical(COLUMN, dy).is_none());
        }
        for key in [
            TileKey {
                level: 255,
                ..COLUMN
            },
            TileKey {
                x: i32::MAX,
                ..COLUMN
            },
            TileKey {
                z: i32::MIN,
                ..COLUMN
            },
        ] {
            assert!(DrawKey::vertical(key, 640).is_none());
        }
    }
}
