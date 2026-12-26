//! Continue displaying exactly one confirmed far scene through a short
//! vertical handoff. The new quadtree and the new donor map upload in
//! the background, with their own cull slots. Intact pieces keep their
//! allocations. On shared moves only a cut through a piece needs a copy.
use super::slices::Coverage;
use super::{DVec3, DrawKey, Duration, FxHashSet, Instant, Renderer, Tiles};
use crate::gfx::TerrainVertex;

// Include both the main mesh and any stand-in, packed or unpacked, in
// the extra vertex allowance. Page slack and external indices are extra.
const ARENA_BYTES: u64 = 128 * 1024 * 1024;
const TILES: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(6);

mod budget;
mod rollover;

fn vertex_bytes(gpu: &super::SectionGpu) -> u64 {
    let slots = gpu
        .solid_slots
        .saturating_add(u64::from(gpu.translucent) * 4);
    slots.saturating_mul(size_of::<TerrainVertex>() as u64)
}

pub(super) struct Retained<M> {
    pub(super) scene: Tiles<M>,
    center: (i32, i32),
    pub(super) shift: i32,
    pub(super) visible: bool,
    shared: bool,
    pub(super) confirmed: FxHashSet<DrawKey>,
    pub(super) regions: super::regions::Regions,
    // Regions borrowed at the last private rollover cannot be borrowed twice.
    pub(in crate::gfx::lod) inherited: FxHashSet<super::TileKey>,
    // Unlike the local draw offset, this is never reset by a publication.
    travel: i32,
    since: Instant,
    quads: u64,
    bytes: u64,
}

impl<M> Retained<M> {
    pub(super) fn expired(&self, now: Instant) -> bool {
        // Three rapid solo strides can take just over six seconds at
        // low frame rates. Allow one final movement interval to roll
        // forward. An idle view and every shared grant retain their cap.
        let limit = if !self.shared && self.travel.unsigned_abs() == 384 {
            TIMEOUT + Duration::from_secs(2)
        } else {
            TIMEOUT
        };
        now.saturating_duration_since(self.since) >= limit
    }

    fn valid(&self, center: (i32, i32), now: Instant) -> bool {
        self.center.0.abs_diff(center.0) <= 1
            && self.center.1.abs_diff(center.1) <= 1
            && !self.expired(now)
    }

    // In a private world the one-chunk guard rejects a jump between
    // frames. Normal forward flight can cover several chunks before
    // the new landscape finishes. The time and memory caps still apply.
    // A server grant remains anchored to the placement it confirmed.
    fn track(&mut self, center: (i32, i32), now: Instant) -> bool {
        if !self.valid(center, now) {
            return false;
        }
        if !self.shared {
            self.center = center;
        }
        true
    }

    pub(super) fn forget_column(&mut self, key: super::TileKey) {
        self.confirmed.remove(&key.into());
        for dy in self.scene.grid.shifted(self.shift).levels() {
            self.confirmed.remove(&DrawKey { tile: key, dy });
        }
    }

    fn follow(&mut self, delta: i32, center: (i32, i32), now: Instant) -> bool {
        if !self.valid(center, now) {
            return false;
        }
        let shift = self.shift + delta;
        // One more 128-block stride still leaves a full adjacent band
        // ahead of the eye. A shared grant never follows a private move.
        if self.shared || shift.unsigned_abs() > 384 || (self.travel + delta).unsigned_abs() > 384 {
            return false;
        }
        // Never renew the lifetime or attach a second old scene.
        self.regions = super::regions::Regions::for_scene(&self.scene);
        self.confirmed.clear();
        self.shift = shift;
        self.travel += delta;
        true
    }
}

impl<M> Tiles<M> {
    /// The eye in the previous frame is local_y + (new_origin - old_origin).
    /// This changes neither the visible mesh coordinates nor the global eye.
    pub(in crate::gfx) fn presentation(&self, mut camera: DVec3) -> (&Self, DVec3) {
        if let Some(old) = self.retained.as_ref()
            && old.visible
        {
            camera.y += f64::from(old.shift);
            (&old.scene, camera)
        } else {
            (self, camera)
        }
    }

    fn retain_scene(
        &mut self,
        shift: i32,
        center: (i32, i32),
        now: Instant,
        quads: u64,
        bytes: u64,
    ) {
        debug_assert!(self.retained.is_none());
        let scene = std::mem::take(self);
        self.history = scene.history.next();
        self.grid = scene.grid.shifted(shift);
        let regions = super::regions::Regions::for_scene(&scene);
        self.retained = Some(Box::new(Retained {
            scene,
            visible: true,
            shared: false,
            confirmed: Default::default(),
            regions,
            center,
            shift,
            inherited: Default::default(),
            travel: shift,
            since: now,
            quads,
            bytes,
        }));
    }
}

impl Renderer {
    fn free_far_scene(&mut self, scene: Tiles) {
        for tile in scene.into_tiles() {
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
        }
    }

    pub fn release_lod_handoff(&mut self) {
        if let Some(mut old) = self.lods.retained.take() {
            self.lods.resolve_confirmed(&mut old);
            self.free_far_scene(old.scene);
        }
    }

    pub fn lod_handoff(&self) -> Option<(u64, u64)> {
        self.lods
            .retained
            .as_ref()
            .filter(|scene| scene.visible)
            .map(|scene| (scene.quads, scene.bytes))
    }

    fn whole_scene_cost(&self) -> Option<(u64, u64)> {
        let mut bytes = 0u64;
        let mut quads = 0u64;
        for (index, (_, tile)) in self.lods.active_tiles().enumerate() {
            if index >= TILES {
                return None;
            }
            let mesh = tile.drawn();
            if tile.shown.is_some() && !(tile.alone && tile.dying.is_some()) {
                quads += u64::from(mesh.solid) + u64::from(mesh.translucent);
            }
            for gpu in std::iter::once(&*tile.mesh).chain(tile.previous.iter().map(|t| &t.mesh)) {
                bytes = bytes.saturating_add(vertex_bytes(gpu));
                if bytes > ARENA_BYTES {
                    return None;
                }
            }
        }
        (quads > 0).then_some((quads, bytes))
    }

    /// A shared window keeps at most one unrenderable set of allocations.
    /// The new source must confirm the complete mesh before one can be reused.
    pub fn reserve_far_scene(&mut self, delta: i32, center: (i32, i32)) {
        if delta == 0
            || delta.unsigned_abs() >= 640
            || delta % 16 != 0
            || self.capture_copies.is_some()
            || !self.lods.history.enabled()
        {
            self.clear_lods();
            return;
        }
        if let Some(old) = self.lods.retained.take() {
            self.free_far_scene(old.scene);
        }
        let Some((quads, bytes)) = self.bounded_scene(center) else {
            self.clear_lods();
            return;
        };
        self.lods
            .retain_scene(delta, center, Instant::now(), quads, bytes);
        let old = self.lods.retained.as_mut().unwrap();
        old.visible = false;
        old.shared = true;
        self.reset_lod_batches();
    }

    /// A settled server has identified an unchanged subset of this exact
    /// move. Discard ineligible geometry from every pass before drawing.
    /// No hidden reservation may displace a newer view already on screen.
    pub fn confirm_far_overlap(
        &mut self,
        dy: i32,
        center: (i32, i32),
        allowed: impl Fn(super::TileKey, [f32; 2]) -> bool,
    ) {
        if self.capture_copies.is_some()
            || self.lods.active_tiles().next().is_some()
            || self.lod_pending.is_some()
        {
            return;
        }
        let Some(old) = &mut self.lods.retained else {
            return;
        };
        if !old.shared
            || old.visible
            || old.shift != dy
            || old.center != center
            || old.expired(Instant::now())
        {
            return;
        }
        let mut quads = 0u64;
        let mut bytes = 0u64;
        let mut rejected = Vec::new();
        for (key, tile, eligibility) in old.scene.shared_pieces(&allowed) {
            match eligibility {
                Coverage::Complete => {
                    let gpu = &tile.mesh;
                    bytes = bytes.saturating_add(vertex_bytes(gpu));
                    quads += u64::from(gpu.solid) + u64::from(gpu.translucent);
                }
                Coverage::Boundary => rejected.push((key, Some(tile.gpu_y))),
                Coverage::Drop => rejected.push((key, None)),
            }
        }
        if quads == 0 && !rejected.iter().any(|(_, y)| y.is_some()) {
            return;
        }
        let mut old = self.lods.retained.take().unwrap();
        old.scene.invalidate_visible();
        // The host's read-only bands have their own revocable scope. A
        // shared confirmation only covers its primary horizontal meshes.
        old.scene.history.forget_vertical();
        for tile in std::mem::take(&mut old.scene.vertical).into_values() {
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
        }
        // A low cave face must not remove the water and beach stored
        // beside it. Spend a bounded amount of work on the closest cut
        // meshes. Every pass sees the same physically restricted buffers.
        rejected.sort_unstable_by_key(|&(key, _)| (budget::distance(key, center), key));
        let mut work = 256 * 1024;
        let mut copies = 0;
        let mut copied = 0;
        let mut extra = (ARENA_BYTES - bytes).min(8 << 20);
        for (key, offset) in rejected {
            let clipped = offset
                .filter(|_| extra > 0 && copies < 1024)
                .and_then(|offset| {
                    old.scene
                        .history
                        .clipped(key, offset, &mut work, |y| allowed(key.tile, y))
                });
            old.scene.history.forget(key);
            if let Some(mesh) = clipped
                && let Some(tile) = old.scene.get_drawn_mut(&key)
                && let Some(mut bounds) = super::Bounds::mesh(&mesh)
                && let Some(gpu) = self.upload_mesh(&mesh, crate::mesher::TILED_UV_STEPS as u16)
            {
                let cost = vertex_bytes(&gpu);
                copies += 1;
                if cost <= extra {
                    extra -= cost;
                    bytes += cost;
                    let faces = u64::from(gpu.solid) + u64::from(gpu.translucent);
                    copied += faces;
                    quads += faces;
                    bounds.min.y += tile.gpu_y as f32;
                    bounds.max.y += tile.gpu_y as f32;
                    tile.bounds = bounds;
                    self.release_mesh(std::mem::replace(&mut *tile.mesh, gpu));
                    continue;
                }
                self.release_mesh(gpu);
            }
            let rejected = if key.is_slice() {
                old.scene.slices.remove(&key)
            } else {
                old.scene.remove(&key.tile)
            };
            if let Some(tile) = rejected {
                self.lod_cull_free.push(tile.cull_slot);
                self.release_tile(tile);
            }
        }
        self.lods.history.count_temporary_uploads(copies);
        log::debug!(
            "Maxless: retained {quads} shared quads including {copied} on cut surfaces in {copies} uploads"
        );
        if quads == 0 {
            self.free_far_scene(old.scene);
            return;
        }
        old.quads = quads;
        old.bytes = bytes;
        old.visible = true;
        self.lods.retained = Some(old);
    }

    pub fn shared_lod_handoff(&self) -> bool {
        self.lods
            .retained
            .as_ref()
            .is_some_and(|old| old.shared && old.visible)
    }

    pub fn has_far_reserve(&self) -> bool {
        self.lods.retained.is_some()
    }

    /// Only a confirmed continuous solo shift has this authority. Jumps,
    /// uncertain edits, sharing the world and captures use the normal clear.
    pub fn shift_far_scene(&mut self, delta: i32, center: (i32, i32)) {
        let now = Instant::now();
        if delta == 0
            || delta.unsigned_abs() > 128
            || delta % 16 != 0
            || self.capture_copies.is_some()
        {
            self.clear_lods();
            return;
        }
        let mut inherited = FxHashSet::default();
        let mut travel = delta;
        let mut since = now;
        if let Some(mut previous) = self.lods.retained.take() {
            let bridge = previous.can_bridge(delta, center, now);
            if !bridge
                && previous.visible
                && !previous.shared
                && previous.follow(delta, center, now)
            {
                let partial = std::mem::take(&mut self.lods);
                // Count work already submitted even when the player turns
                // around before this replacement can be presented.
                self.lods.history = partial.history.next();
                self.free_far_scene(partial);
                self.lods.grid = previous.scene.grid.shifted(previous.shift);
                self.lods.retained = Some(previous);
                self.reset_lod_batches();
                return;
            }
            // A further private stride can catch the new scene mid-upload.
            // Preserve whole, still-visible groups instead of promoting a
            // half-built view. The same geometry may bridge only once.
            if bridge {
                if previous.travel != 3 * delta {
                    // Preserve a completed region across the very next
                    // stride without renewing the fallback's lifetime.
                    travel += previous.travel;
                    since = previous.since;
                }
                let mut discarded = Vec::new();
                inherited = self.lods.bridge(&mut previous, &mut discarded);
                for tile in discarded {
                    self.lod_cull_free.push(tile.cull_slot);
                    self.release_tile(tile);
                }
            } else {
                // A matching allocation is still owned by the previous scene
                // until the staging scene explicitly takes possession.
                if previous.visible && !previous.shared {
                    self.lods.resolve_confirmed(&mut previous);
                }
                self.free_far_scene(previous.scene);
            }
        }
        let Some((quads, bytes)) = self.bounded_scene(center) else {
            self.clear_lods();
            return;
        };
        self.lods.retain_scene(delta, center, since, quads, bytes);
        let old = self.lods.retained.as_mut().unwrap();
        old.inherited = inherited;
        old.travel = travel;
        self.reset_lod_batches();
    }

    /// Finish remaining regions together. Expiry is independent of
    /// successful sampling, so a permanently missing tile cannot pin memory.
    pub fn present_lods(&mut self, camera: [f64; 3], ready: bool) {
        let Some(old) = &mut self.lods.retained else {
            return;
        };
        let now = Instant::now();
        let center = (
            (camera[0].floor() as i32) >> 4,
            (camera[2].floor() as i32) >> 4,
        );
        if !old.track(center, now)
            || (ready && self.lod_pending.is_none() && !self.lod_tracker.has_fading())
            || self.capture_copies.is_some()
        {
            self.release_lod_handoff();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Bounds, DrawKey, FADE, Frustum, Tile, TileKey, Vec3};
    use super::*;
    use crate::mesher::SectionMesh;

    fn tile(id: u32, now: Instant) -> Tile<u32> {
        Tile {
            gpu_y: 0,
            mesh: Box::new(id),
            bounds: Bounds {
                min: Vec3::ZERO,
                max: Vec3::splat(16.),
            },
            shown: Some(now.checked_sub(FADE).unwrap_or(now)),
            dying: None,
            alone: false,
            previous: None,
            cull_slot: id,
        }
    }

    const KEY: TileKey = TileKey {
        x: 0,
        z: 0,
        level: 0,
    };

    #[test]
    fn maxless_settled_view_rechecks_fades_translation_visibility_and_order() {
        let now = Instant::now();
        let all = Frustum::boxed(Vec3::splat(-10_000.), Vec3::splat(10_000.));
        let below = Frustum::boxed(Vec3::splat(-10_000.), Vec3::splat(-32.));
        let mut scene = Tiles::default();
        let mut scratch = Vec::new();
        let mut draw = |scene: &mut Tiles<u32>, eye: DVec3, view: Option<&Frustum>, t| {
            let visible = scene.take_visible(eye, view, t, &mut scratch);
            let observed = visible
                .iter()
                .map(|v| (v.key, v.origin, v.fade))
                .collect::<Vec<_>>();
            let mut fresh = Vec::new();
            if let Some(view) = view {
                scene.visible(eye, view, t, &mut fresh);
                fresh.sort_unstable_by_key(|v| (v.distance, v.key));
            }
            assert_eq!(
                observed,
                fresh
                    .iter()
                    .map(|v| (v.key, v.origin, v.fade))
                    .collect::<Vec<_>>()
            );
            scene.restore_visible(visible);
            observed
        };
        for x in -150..=150 {
            scene.insert(TileKey { x, ..KEY }, tile((x + 151) as u32, now));
        }
        let up = DrawKey { tile: KEY, dy: 640 };
        scene.vertical.insert(up, tile(380, now));
        let eye = DVec3::ZERO;
        for _ in 0..2 {
            assert_eq!(draw(&mut scene, eye, Some(&all), now).len(), 302);
        }
        scene.get_mut(&KEY).unwrap().shown = Some(now);
        draw(&mut scene, eye, Some(&all), now);
        draw(&mut scene, eye, Some(&all), now + FADE);
        scene.remove(&KEY);
        assert_eq!(draw(&mut scene, eye, Some(&all), now + FADE).len(), 301);
        assert!(draw(&mut scene, eye, Some(&below), now + FADE).is_empty());
        assert!(draw(&mut scene, eye, None, now + FADE).is_empty());
        draw(&mut scene, eye, Some(&all), now + FADE);
        scene.retain_scene(128, (0, 0), now, 2, 192);
        let moved = draw(&mut scene, DVec3::Y * -128., Some(&all), now + FADE);
        assert_eq!(moved.iter().find(|(k, _, _)| *k == up).unwrap().1[1], 640.);
        scene.retained.as_mut().unwrap().visible = false;
        assert!(draw(&mut scene, DVec3::Y * -128., Some(&all), now + FADE).is_empty());
    }

    #[test]
    fn maxless_scene_handoff_preserves_camera_space_and_slot_identity() {
        let now = Instant::now();
        let upper = DrawKey { tile: KEY, dy: 640 };
        let view = Frustum::boxed(Vec3::splat(-1200.), Vec3::splat(1200.));
        let observe = |lods: &Tiles<u32>, eye: f64| {
            let mut visible = Vec::new();
            lods.visible(DVec3::new(0.5, eye, 0.5), &view, now, &mut visible);
            visible.sort_unstable_by_key(|v| v.key);
            visible
                .into_iter()
                .map(|v| (lods[&v.key].cull_slot, v.origin, v.distance))
                .collect::<Vec<_>>()
        };
        for dy in [-128, 16, 128] {
            let mut lods = Tiles::default();
            lods.insert(KEY, tile(1, now));
            lods.vertical.insert(upper, tile(2, now));
            let before = observe(&lods, 224.125);
            assert_eq!(before.len(), 2);
            lods.retain_scene(dy, (0, 0), now, 2, 48);
            // New and old may use every one of the same numeric keys.
            lods.insert(KEY, tile(3, now));
            lods.vertical.insert(upper, tile(4, now));
            assert_eq!(observe(&lods, 224.125 - f64::from(dy)), before);
            let (shadow, eye) = lods.presentation(DVec3::new(0.5, 224.125 - f64::from(dy), 0.5));
            assert_eq!(eye.y, 224.125);
            assert_eq!(shadow.get(&KEY).unwrap().cull_slot, 1);
            assert_eq!(lods.get(&KEY).unwrap().cull_slot, 3);
            assert_eq!(lods.get_drawn_mut(&upper).unwrap().cull_slot, 2);
            assert_eq!(lods.values().count(), 4);
            for t in lods.values_mut() {
                *t.mesh += 100;
            }
            assert_eq!(*lods[&upper].mesh, 102);
            let old = lods.retained.take().unwrap();
            assert_eq!(old.scene.into_tiles().count(), 2);
            assert_eq!(lods.values().count(), 2);
            assert_eq!(*lods[&upper].mesh, 104);
        }
    }

    #[test]
    fn maxless_scene_handoff_cell_walk_matches_all_presentation_owners() {
        let now = Instant::now();
        for step in [-128, -16, 16, 128] {
            let mut lods = Tiles::default();
            let mut id = 0;
            let mut grid = |lods: &mut Tiles<u32>, base| {
                for z in -12..=12 {
                    for x in -12..=12 {
                        let key = TileKey { x, z, level: 0 };
                        id += 1;
                        let mut t = tile(id, now);
                        t.bounds.min.y += base as f32;
                        t.bounds.max.y += base as f32;
                        t.gpu_y = base;
                        lods.insert(key, t);
                        if (x + z) % 3 == 0 {
                            id += 1;
                            lods.slices
                                .insert(DrawKey { tile: key, dy: 72 }, tile(id, now));
                        }
                        if (x + z) % 5 == 0 {
                            id += 1;
                            lods.vertical.insert(
                                DrawKey {
                                    tile: key,
                                    dy: -640,
                                },
                                tile(id, now),
                            );
                        }
                    }
                }
            };
            grid(&mut lods, 0);
            lods.retain_scene(step, (0, 0), now, 1, 32);
            grid(&mut lods, -step);
            let old = lods.retained.as_mut().unwrap();
            old.regions
                .publish(&[(TileKey { x: -1, ..KEY }, true), (KEY, true)]);
            let time = now + FADE;
            for y in [-644., -f64::from(step), 48.] {
                let eye = DVec3::new(-12.25, y + 0.125, 32.75);
                let view = Frustum::boxed(Vec3::splat(-88.), Vec3::splat(92.));
                let mut actual = Vec::new();
                lods.visible(eye, &view, time, &mut actual);
                let list = |v: super::super::Visible| (v.key, v.distance, v.origin, v.fade);
                let mut expected: Vec<_> = lods
                    .presented_tiles(eye)
                    .filter_map(|(k, t, e)| t.visible(k, e, &view, time, Some(now)))
                    .map(list)
                    .collect();
                let mut result: Vec<_> = actual.into_iter().map(list).collect();
                result.sort_unstable_by_key(|v| v.0);
                expected.sort_unstable_by_key(|v| v.0);
                assert!(!expected.is_empty());
                assert_eq!(result, expected);
            }
        }
    }

    #[test]
    fn maxless_scene_handoff_publishes_only_complete_regions_and_reverses_without_a_copy() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        lods.history.enable();
        let left = super::super::TileKey { x: -1, ..KEY };
        let band = DrawKey { tile: KEY, dy: 640 };
        let island = DrawKey { tile: KEY, dy: 72 };
        let relocated = DrawKey { tile: KEY, dy: -56 };
        lods.insert(left, tile(1, now));
        lods.insert(KEY, tile(2, now));
        lods.vertical.insert(band, tile(3, now));
        lods.slices.insert(island, tile(4, now));
        let mut faces = quad(5);
        faces.translucent.clear();
        lods.history.record(island, &faces);
        lods.retain_scene(128, (0, 0), now, 4, 96);
        lods.insert(left, tile(5, now));
        lods.insert(KEY, tile(6, now));
        lods.vertical.insert(band, tile(7, now));
        assert!(lods.claim(relocated, &faces));
        let camera = DVec3::new(0.5, 20., 0.5);
        let all = Frustum::boxed(Vec3::splat(-2048.), Vec3::splat(2048.));
        let layers = |lods: &mut Tiles<u32>| {
            let mut visible = Vec::new();
            lods.visible(camera, &all, now + FADE, &mut visible);
            let mut draws = visible
                .iter()
                .map(|v| {
                    let slot = lods[&v.key].cull_slot;
                    assert_eq!(slot, lods.get_drawn_mut(&v.key).unwrap().cull_slot);
                    (slot, v.origin[1] as i32)
                })
                .collect::<Vec<_>>();
            draws.sort_unstable();
            let mut shadows = lods
                .presented_tiles(camera)
                .map(|(k, t, eye)| (t.cull_slot, k.dy - eye.y as i32))
                .collect::<Vec<_>>();
            shadows.sort_unstable();
            assert_eq!(draws, shadows);
            draws
        };
        let before = layers(&mut lods);
        assert_eq!(before, [(1, -148), (2, -148), (3, 492), (4, -76)]);
        let regions = &mut lods.retained.as_mut().unwrap().regions;
        regions.publish(&[(left, true), (KEY, true), (KEY.parent(), false)]);
        assert_eq!(layers(&mut lods), [(2, -148), (3, 492), (4, -76), (5, -20)]);
        let regions = &mut lods.retained.as_mut().unwrap().regions;
        regions.publish(&[(left, false), (KEY, true), (KEY.parent(), true)]);
        assert_eq!(layers(&mut lods), [(4, -76), (5, -20), (6, -20), (7, 620)]);
        assert_eq!(lods[&relocated].cull_slot, 4);
        assert!(lods.retained.as_mut().unwrap().follow(-128, (0, 0), now));
        assert_eq!(layers(&mut lods), [(1, -20), (2, -20), (3, 620), (4, 52)]);
    }

    #[test]
    fn maxless_hidden_replacement_shadows_and_captures_follow_only_the_authorized_scene() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        lods.insert(KEY, tile(1, now));
        let old_only = DrawKey { tile: KEY, dy: 640 };
        lods.vertical.insert(old_only, tile(2, now));
        lods.retain_scene(128, (0, 0), now, 2, 48);
        lods.retained.as_mut().unwrap().visible = false;
        let camera = DVec3::new(0.5, 93., 0.5);
        assert_eq!(lods.presented_tiles(camera).count(), 0);
        lods.insert(KEY, tile(3, now));
        let draws = |lods: &Tiles<u32>| {
            let mut chosen = lods
                .presented_tiles(camera)
                .map(|(k, t, eye)| {
                    assert_eq!(lods[&k].cull_slot, t.cull_slot);
                    (t.cull_slot, eye.y as i32)
                })
                .collect::<Vec<_>>();
            chosen.sort_unstable();
            chosen
        };
        assert_eq!(draws(&lods), [(3, 93)]);
        assert_eq!(lods.allocated_tiles().count(), 3);
        lods.retained.as_mut().unwrap().visible = true;
        assert_eq!(draws(&lods), [(1, 221), (2, 221)]);
    }

    #[test]
    fn maxless_hidden_replacement_finishes_its_fade_before_switching() {
        let now = Instant::now();
        for displaying_old in [false, true] {
            let mut lods = Tiles::default();
            let mut tracker = super::super::LodTracker::default();
            lods.insert(KEY, tile(1, now));
            lods.retain_scene(128, (0, 0), now, 1, 24);
            lods.retained.as_mut().unwrap().visible = displaying_old;
            let parent = KEY.parent();
            lods.insert(parent, tile(2, now));
            let mut child = tile(3, now);
            child.shown = None;
            lods.insert(KEY, child);
            tracker.record_uploaded(KEY, false, false);
            tracker.finish_batch(
                &mut lods,
                [parent].into_iter().collect(),
                None,
                &Default::default(),
                now,
            );
            // A hidden reserve cannot stand in for a live transition.
            let start = lods.get(&KEY).unwrap().shown.unwrap();
            assert_eq!(now.duration_since(start) >= FADE, displaying_old);
            assert_eq!(
                tracker.collect_faded(&lods, now).contains(&parent),
                displaying_old
            );
        }
    }

    #[test]
    fn maxless_rapid_shifts_follow_private_flight_without_extending_a_grant() {
        let now = Instant::now();
        for shared in [false, true] {
            let mut lods = Tiles::default();
            lods.insert(KEY, tile(1, now));
            lods.retain_scene(128, (-1, -1), now, 1, 24);
            let old = lods.retained.as_mut().unwrap();
            old.shared = shared;
            assert!(old.track((0, 0), now + Duration::from_millis(500)));
            assert_eq!(old.track((1, 1), now + Duration::from_secs(1)), !shared);
            if shared {
                assert_eq!(old.center, (-1, -1));
            } else {
                assert!(old.track((2, 1), now + Duration::from_secs(2)));
                assert!(!old.track((4, 1), now + Duration::from_secs(3)));
                assert_eq!(old.center, (2, 1));
            }
            assert!(!old.track(old.center, now + TIMEOUT));
        }
    }

    #[test]
    fn maxless_early_publication_keeps_air_and_does_not_revive_a_faded_island() {
        let now = Instant::now();
        let faded = TileKey { x: -6, ..KEY };
        let stable = TileKey { x: 6, ..KEY };
        let mut old_tile = tile(2, now);
        old_tile.dying = Some(now.checked_sub(FADE).unwrap());
        old_tile.alone = true;
        let mut lods = Tiles::default();
        lods.insert(KEY, tile(1, now));
        lods.insert(faded, old_tile);
        lods.insert(stable, tile(3, now));
        lods.retain_scene(-128, (0, 0), now, 3, 72);
        lods.insert(faded, tile(4, now));
        let mut old = lods.retained.take().unwrap();
        assert!(!old.can_bridge(-128, (0, 0), now));
        old.regions
            .publish(&[(KEY, true), (faded, false), (stable, false)]);
        assert!(old.can_bridge(-128, (0, 0), now));
        let mut freed = Vec::new();
        assert!(lods.bridge(&mut old, &mut freed).is_empty());
        assert!(lods.get(&KEY).is_none());
        assert_eq!(lods.get(&faded).unwrap().cull_slot, 4);
        assert_eq!(lods.get(&stable).unwrap().gpu_y(), 128);
        assert_eq!(freed.len(), 2);
    }

    #[test]
    fn maxless_rollover_bridges_one_generation_and_respects_new_air_and_confirmed_slices() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        let upper = TileKey { x: 4, ..KEY };
        let empty = TileKey { x: 8, ..KEY };
        let lower = DrawKey {
            tile: KEY,
            dy: -640,
        };
        let slab = DrawKey {
            tile: upper,
            dy: -184,
        };
        let moved = DrawKey {
            tile: upper,
            dy: 200,
        };
        lods.vertical.insert(lower, tile(1, now));
        lods.insert(upper, tile(2, now));
        lods.slices.insert(slab, tile(3, now));
        lods.insert(empty, tile(4, now));
        lods.retain_scene(-384, (0, 0), now, 4, 96);
        lods.insert(KEY, tile(5, now));
        lods.insert(upper, tile(6, now));
        let mut old = lods.retained.take().unwrap();
        old.confirmed.insert(moved);
        old.regions
            .publish(&[(KEY, false), (upper, true), (empty, true)]);
        assert!(old.can_bridge(-128, (0, 0), now));
        assert!(!old.can_bridge(128, (0, 0), now));
        assert!(old.can_bridge(-128, (0, 0), now + Duration::from_millis(6500)));
        assert!(!old.can_bridge(-128, (0, 0), now + Duration::from_secs(8)));
        assert!(!old.can_bridge(-128, (4, 0), now));
        old.shared = true;
        assert!(!old.can_bridge(-128, (0, 0), now));
        old.shared = false;
        let mut freed = Vec::new();
        let inherited = lods.bridge(&mut old, &mut freed);
        assert_eq!(inherited, [KEY].into_iter().collect());
        assert_eq!(lods.slices[&moved].cull_slot, 3);
        assert_eq!(lods.vertical[&lower].bounds.min.y, 384.);
        assert!(lods.get(&empty).is_none());
        assert_eq!(lods.get(&upper).unwrap().cull_slot, 6);
        lods.retain_scene(-128, (0, 0), now, 3, 72);
        lods.retained.as_mut().unwrap().inherited = inherited;
        let mut presented = lods
            .presented_tiles(DVec3::ZERO)
            .map(|(k, t, eye)| (t.cull_slot, k.dy + t.gpu_y() - eye.y as i32))
            .collect::<Vec<_>>();
        presented.sort_unstable();
        assert_eq!(presented, [(1, -128), (3, 328), (6, 128)]);
        let mut old = lods.retained.take().unwrap();
        assert!(old.follow(-128, (0, 0), now));
        assert!(old.follow(-128, (0, 0), now));
        lods.vertical.insert(lower, tile(7, now));
        lods.bridge(&mut old, &mut freed);
        assert_eq!(lods.vertical[&lower].cull_slot, 7);
        let mut slots: Vec<_> = freed
            .into_iter()
            .chain(lods.into_tiles())
            .map(|t| t.cull_slot)
            .collect();
        slots.sort_unstable();
        assert_eq!(slots, [1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn maxless_rapid_shifts_never_nest_or_renew_the_retained_scene() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        lods.insert(KEY, tile(1, now));
        lods.retain_scene(128, (2, 3), now, 1, 24);
        let old = lods.retained.as_mut().unwrap();
        assert!(old.follow(128, (3, 3), now + Duration::from_secs(2)));
        assert!(old.follow(128, (3, 3), now + Duration::from_secs(2)));
        assert!(!old.follow(128, (3, 3), now + Duration::from_secs(2)));
        assert!(!old.follow(-128, (4, 3), now + Duration::from_secs(2)));
        assert_eq!(old.shift, 384);
        assert!(old.follow(-128, (2, 3), now + Duration::from_secs(3)));
        assert!(!old.follow(-128, (2, 3), now + TIMEOUT));
        assert!(old.scene.retained.is_none());
        lods.insert(KEY, tile(2, now));
        let mut slots: Vec<_> = lods.into_tiles().map(|tile| tile.cull_slot).collect();
        slots.sort_unstable();
        assert_eq!(slots, [1, 2]);
    }

    fn quad(y: i32) -> SectionMesh {
        let mut mesh = SectionMesh::default();
        for [x, z] in [[0., 0.], [1., 0.], [1., 1.], [0., 1.]] {
            let v = TerrainVertex::new([x, y as f32, z], [x, z], 3, 0x55aa, 0xf0);
            mesh.solid.push(v);
            mesh.translucent.push(TerrainVertex {
                pos: [x, y as f32 + 0.5, z],
                ..v
            });
        }
        mesh
    }

    /// Different sampling inputs can yield exactly the same final faces.
    /// Match a fresh submission with both old opaque bands and its water.
    #[test]
    fn maxless_slices_revalidate_regenerated_groups_at_their_actual_placement() {
        let make = |dy: i32| {
            let mut root = quad(17 + dy);
            root.far_slices = [72, 200]
                .map(|base| {
                    let mut piece = quad(12 + base / 128);
                    piece.translucent.clear();
                    (base + dy, piece)
                })
                .into();
            root
        };
        let now = Instant::now();
        let key: DrawKey = KEY.into();
        for shift in [16, 128, -128] {
            let mut lods = Tiles::default();
            lods.history.enable();
            let source = make(0);
            lods.insert(KEY, tile(1, now));
            for (i, (dy, part)) in source.far_slices.iter().enumerate() {
                let band = DrawKey { dy: *dy, ..key };
                lods.slices.insert(band, tile(2 + i as u32, now));
                lods.history.record(band, part);
            }
            lods.record_root(key, &source);
            assert!(
                lods.already_drawn(key, &make(0)),
                "identical complete group uploaded twice"
            );
            assert!(!lods.already_drawn(key, &quad(17)));
            lods.retain_scene(shift, (0, 0), now, 3, 4096);
            lods.retained.as_mut().unwrap().visible = false;
            let mut changed = make(-shift);
            changed.far_slices[0].1.solid[2].light ^= 1;
            assert!(!lods.claim(key, &changed), "a changed face was hidden");
            changed = make(-shift);
            changed.translucent[3].uv[0] ^= 1;
            assert!(!lods.claim(key, &changed), "water phase changed");
            changed = make(-shift);
            changed.far_slices[0].0 += 128;
            assert!(!lods.claim(key, &changed), "two bands in the same slot");
            assert!(!lods.claim(key, &make(0)), "wrong absolute position");
            let prior = lods.retained.as_mut().unwrap();
            let at = DrawKey { dy: 200, ..key };
            let absent = prior.scene.slices.remove(&at).unwrap();
            assert!(
                !lods.claim(key, &make(-shift)),
                "part of the old allocation is gone"
            );
            lods.retained
                .as_mut()
                .unwrap()
                .scene
                .slices
                .insert(at, absent);
            assert!(lods.claim(key, &make(-shift)));
            assert_eq!(lods.history.reused, 3);
            assert_eq!(lods.slices.len(), 2);
            assert_eq!(lods.get(&KEY).unwrap().gpu_y, -shift);
            assert!(lods.already_drawn(key, &make(-shift)));
            assert!(!lods.already_drawn(key, &source));
        }
    }

    #[test]
    fn maxless_slices_verify_the_staged_root_with_a_confirmed_borrowed_slab() {
        let now = Instant::now();
        let key: DrawKey = KEY.into();
        let mut lods = Tiles::default();
        lods.history.enable();
        let donor = DrawKey { dy: 200, ..key };
        let mut part = quad(12);
        part.translucent.clear();
        lods.slices.insert(donor, tile(1, now));
        lods.history.record(donor, &part);
        lods.retain_scene(128, (0, 0), now, 1, 4096);
        let band = DrawKey { dy: 72, ..key };
        assert!(lods.claim(band, &part));
        let mut root = quad(-113);
        root.far_slices = vec![(band.dy, part)].into();
        let mut staged = tile(2, now);
        staged.shown = None;
        lods.insert(KEY, staged);
        lods.record_root(key, &root);
        assert!(lods.already_drawn(key, &root), "identical pending upload");
        root.far_slices[0].1.solid[1].light ^= 1;
        assert!(!lods.already_drawn(key, &root), "stale light");
        root.far_slices[0].1.solid[1].light ^= 1;
        lods.retained.as_mut().unwrap().confirmed.remove(&band);
        assert!(!lods.already_drawn(key, &root), "withdrawn slab");
    }

    #[test]
    fn maxless_slices_verify_the_staged_gpu_copy_during_handoff() {
        let now = Instant::now();
        let key: DrawKey = KEY.into();
        let mut lods = Tiles::default();
        lods.history.enable();
        lods.insert(KEY, tile(1, now));
        lods.history.record(key, &quad(15));
        lods.retain_scene(128, (0, 0), now, 2, 4096);
        lods.retained.as_mut().unwrap().visible = true;
        assert!(!lods.already_drawn(key, &quad(-113)));
        lods.insert(KEY, tile(2, now));
        lods.history.record(key, &quad(-115));
        assert!(
            lods.already_drawn(key, &quad(-115)),
            "the working view already has these faces"
        );
        assert!(!lods.already_drawn(key, &quad(-113)));
        lods.get_mut(&KEY).unwrap().dying = Some(now);
        assert!(!lods.already_drawn(key, &quad(-115)));
    }

    #[test]
    fn maxless_slices_recover_a_complete_input_only_with_all_original_allocations() {
        for visible in [true, false] {
            let now = Instant::now();
            let root: DrawKey = KEY.into();
            let mut lods = Tiles::default();
            lods.history.enable();
            lods.insert(KEY, tile(1, now));
            let mut mesh = quad(17);
            for base in [64, 192] {
                for y in 1..=18 {
                    mesh.solid.extend(quad(y + base).solid);
                }
            }
            let sorted = |vertices: &[TerrainVertex], shift: f32| {
                let mut bytes: Vec<_> = vertices
                    .iter()
                    .copied()
                    .map(|mut v| {
                        v.pos[1] += shift;
                        bytemuck::bytes_of(&v).to_vec()
                    })
                    .collect();
                bytes.sort_unstable();
                bytes
            };
            let wanted = sorted(&mesh.solid, -128.);
            mesh.group_maxless_faces(Default::default());
            assert_eq!(mesh.far_slices.len(), 2);
            for (i, (dy, part)) in mesh.far_slices.iter().enumerate() {
                let band = DrawKey { dy: *dy, ..root };
                lods.slices.insert(band, tile(i as u32 + 2, now));
                lods.history.record(band, part);
            }
            lods.record_root(root, &mesh);
            assert!(lods.history.relocated(root, -16).is_some());
            assert!(lods.history.relocated(root, -15).is_none());
            assert!(lods.history.relocated(root, 256).is_none());
            let moved = lods.history.relocated(root, -128).unwrap();
            let fallback = moved.far_fallback().unwrap();
            assert_eq!(wanted, sorted(&fallback.solid, 0.));
            assert_eq!(fallback.translucent[0].pos[1], -110.5);
            lods.retain_scene(128, (0, 0), now, 38, 4096);
            let old = lods.retained.as_mut().unwrap();
            old.visible = visible;
            let band = DrawKey { dy: 200, ..root };
            let missing = old.scene.slices.remove(&band).unwrap();
            assert!(!lods.claim(root, &moved));
            let old = lods.retained.as_mut().unwrap();
            assert!(old.confirmed.is_empty());
            old.scene.slices.insert(band, missing);
            assert!(lods.claim(root, &moved));
            let mut old = lods.retained.take().unwrap();
            if visible {
                assert_eq!(old.confirmed.len(), 3);
                let mut entries = old.confirmed.iter().copied().collect::<Vec<_>>();
                old.forget_column(KEY);
                assert!(old.confirmed.is_empty());
                entries.sort_by_key(|key| key.dy == 0);
                for key in entries {
                    lods.transfer(&mut old.scene, key, 128);
                }
            }
            assert!(old.scene.slices.is_empty());
            assert_eq!(lods.slices.len(), 2);
            assert_eq!(lods.history.reused, 3);
            assert_eq!(lods.get(&KEY).unwrap().gpu_y, -128);
            assert!(lods.already_drawn(root, &moved));
            assert!(
                !lods.already_drawn(root, &quad(-111)),
                "a bare parent is not a group"
            );
            drop(moved);
            lods.history.forget(DrawKey { dy: -56, ..root });
            assert!(lods.history.relocated(root, 0).is_none());
        }
    }

    #[test]
    fn maxless_slices_keep_the_actual_geometry_and_water_order() {
        fn faces(vertices: &[TerrainVertex]) -> Vec<Vec<u8>> {
            let mut records: Vec<_> = vertices
                .chunks_exact(4)
                .map(|quad| bytemuck::cast_slice::<_, u8>(quad).to_vec())
                .collect();
            records.sort();
            records
        }
        let mut mesh = quad(63);
        mesh.solid[2].pos[1] = 65.;
        mesh.solid[3].pos[1] = 65.;
        mesh.translucent.extend(quad(-65).translucent);
        for v in &mut mesh.translucent {
            v.layer = 5;
        }
        for base in crate::lod::slices::Grid::default().levels() {
            for y in 1..=18 {
                let mut q = quad(base + y);
                q.solid[0].light = y as u16;
                mesh.solid.extend(q.solid);
            }
        }
        let expected = faces(&mesh.solid);
        let water = bytemuck::cast_slice::<_, u8>(&mesh.translucent).to_vec();
        mesh.group_maxless_faces(Default::default());
        assert_eq!(mesh.solid.len(), 4, "unbroken crossing face");
        assert_eq!(mesh.far_slices.len(), 5);
        assert_eq!(mesh.sprite_layers, [3, 5]);
        for (_, piece) in &mesh.far_slices {
            assert!(piece.bounds.is_some());
            assert_eq!(piece.solid.len(), 18 * 4);
            assert!(piece.solid.iter().all(|v| (1.0..=18.0).contains(&v.pos[1])));
            assert!(piece.translucent.is_empty());
            assert_eq!(piece.sprite_layers, [3]);
        }
        mesh.sort_solid_for_lod();
        let joined = mesh.joined_maxless_faces();
        assert_eq!(faces(&joined.solid), expected);
        assert_eq!(joined.sprite_layers, [3, 5]);
        assert_eq!(bytemuck::cast_slice::<_, u8>(&joined.translucent), water);
        mesh.clear();
        assert!(mesh.far_slices.is_empty());
        for y in -22..=2 {
            mesh.solid.extend(quad(y).solid);
        }
        mesh.group_maxless_faces(Default::default());
        assert_eq!(mesh.solid.len(), 25 * 4);
        assert!(mesh.far_slices.is_empty(), "preserve a real primary upload");
    }

    #[test]
    fn maxless_slices_are_culled_by_the_shared_grant_in_original_world_space() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        let inside = DrawKey { tile: KEY, dy: 72 };
        let outside = DrawKey {
            tile: KEY,
            dy: -184,
        };
        lods.insert(KEY, tile(1, now));
        lods.slices.insert(inside, tile(2, now));
        lods.slices.insert(outside, tile(3, now));
        let shown = |lods: &Tiles<u32>| {
            lods.shared_pieces(|key, [lo, hi]| key == KEY && lo > 71. && hi < 89.)
                .filter_map(|(key, _, coverage)| {
                    matches!(coverage, Coverage::Complete).then_some(key)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&lods), [inside]);
        lods.get_mut(&KEY).unwrap().dying = Some(now);
        assert!(shown(&lods).is_empty());
        lods.sync_slices(KEY);
        assert_eq!(lods.slices[&inside].dying, Some(now));
        lods.remove(&KEY);
        lods.slices.get_mut(&inside).unwrap().dying = None;
        assert!(shown(&lods).is_empty(), "orphan was never eligible");
    }

    #[test]
    fn maxless_slices_keep_the_shore_but_never_show_a_face_across_a_shared_cut() {
        for (key, offset) in [
            (DrawKey::from(KEY), -128),
            (DrawKey { tile: KEY, dy: -56 }, 0),
        ] {
            let mut lods = Tiles::<u32>::default();
            lods.history.enable();
            let before = -64 - offset - key.dy;
            let mut mesh = quad(before);
            let mut crossing = quad(before + 3).solid;
            crossing[0].pos[1] = (before - 4) as f32;
            mesh.solid.extend(crossing);
            let shore = quad(before + 5);
            mesh.solid.extend_from_slice(&shore.solid);
            mesh.translucent.extend_from_slice(&shore.translucent);
            let valid = |[lo, hi]: [f32; 2]| lo > -64. && hi < 448.;
            lods.history.record(key, &mesh);
            let clip = |budget: &mut usize| lods.history.clipped(key, offset, budget, valid);
            let mut budget = 5;
            assert!(clip(&mut 4).is_none());
            let actual = clip(&mut budget).expect("shore in the shared interval");
            assert_eq!(budget, 0);
            assert_eq!(actual.solid.len(), 4);
            assert!(actual.solid.iter().all(|v| v.pos[1] == (before + 5) as f32));
            assert_eq!(actual.translucent.len(), 4);
            assert!(
                actual
                    .translucent
                    .iter()
                    .all(|v| v.pos[1] == (before + 5) as f32 + 0.5)
            );
            assert!(actual.far_inputs.is_none() && actual.far_match.is_none());
            assert!(
                lods.history
                    .clipped(key, offset, &mut 5, |_| false)
                    .is_none()
            );
            // Individual faces can pass while their combined bounds fail.
            assert!(
                lods.history
                    .clipped(key, offset, &mut 5, |[a, b]| b - a <= 1.)
                    .is_none()
            );
            lods.history.forget(key);
            assert!(lods.history.clipped(key, offset, &mut 5, valid).is_none());
        }
    }

    #[test]
    fn maxless_slices_hold_world_cuts_even_when_players_share_a_window() {
        use crate::lod::slices::Grid;
        let mut grid = Grid::default();
        let mut offset = 0;
        for delta in [0, 128, 64, -16, -128, -48] {
            grid = grid.shifted(delta);
            offset += delta;
            let local = grid.levels().collect::<Vec<_>>();
            assert_eq!(local.len(), if offset % 128 == 0 { 5 } else { 6 });
            assert!(local.iter().all(|&dy| Grid::is_anchor(dy) && dy != 0));
            for y in -192..448 {
                let anchor = local
                    .iter()
                    .filter(|&&base| (base - 8..base + 120).contains(&y))
                    .copied()
                    .collect::<Vec<_>>();
                assert_eq!(anchor.len(), 1);
                let global = y + offset;
                assert_eq!(anchor[0] + offset, (global - 64).div_euclid(128) * 128 + 72);
            }
        }
        assert_eq!(grid, Grid::default());
        for shift in (-128..=128).step_by(16) {
            let mut mesh = quad(63 - shift);
            // This vertical wall crosses a world cut, so it must stay whole.
            mesh.solid[2].pos[1] += 2.;
            mesh.solid[3].pos[1] += 2.;
            for y in 64..96 {
                mesh.solid.extend(quad(y - shift).solid);
            }
            let faces = |vertices: &[TerrainVertex]| {
                let mut records = vertices
                    .chunks_exact(4)
                    .map(|face| bytemuck::cast_slice::<_, u8>(face).to_vec())
                    .collect::<Vec<_>>();
                records.sort_unstable();
                records
            };
            let expected = faces(&mesh.solid);
            mesh.group_maxless_faces(Grid::default().shifted(shift));
            assert_eq!(mesh.solid.len(), 4);
            assert_eq!(mesh.far_slices.len(), 1);
            let (dy, piece) = &mesh.far_slices[0];
            assert_eq!(*dy, 72 - shift);
            assert!(piece.solid.iter().all(|v| (-8.0..24.0).contains(&v.pos[1])));
            let joined = mesh.joined_maxless_faces();
            assert_eq!(faces(&joined.solid), expected);
        }
    }

    #[test]
    fn maxless_slices_relocate_only_the_same_opaque_faces_in_both_directions() {
        let now = Instant::now();
        for shift in (-128..=128).step_by(16).filter(|&shift| shift != 0) {
            let before = 72;
            let after = before - shift;
            for hidden in [false, true] {
                let source = DrawKey {
                    tile: KEY,
                    dy: before,
                };
                let target = DrawKey {
                    tile: KEY,
                    dy: after,
                };
                let mut piece = quad(11);
                piece.translucent.clear();
                let mut lods = Tiles::default();
                lods.history.enable();
                lods.insert(KEY, tile(1, now));
                lods.slices.insert(source, tile(2, now));
                lods.history.record(source, &piece);
                lods.retain_scene(shift, (0, 0), now, 2, 192);
                lods.retained.as_mut().unwrap().visible = !hidden;
                let mut root = tile(3, now);
                root.shown = None;
                lods.insert(KEY, root);
                assert!(!lods.claim(source, &piece), "different absolute height");
                piece.solid[2].light ^= 1;
                assert!(!lods.claim(target, &piece));
                piece.solid[2].light ^= 1;
                assert!(lods.claim(target, &piece));
                assert_eq!(lods.slices.contains_key(&target), hidden);
                let mut old = lods.retained.take().unwrap();
                for key in old.confirmed.drain() {
                    lods.transfer(&mut old.scene, key, old.shift);
                }
                let moved = &lods.slices[&target];
                assert_eq!(moved.cull_slot, 2);
                assert!(moved.shown.is_none(), "must wait for its parent");
                assert_eq!(moved.gpu_y(), 0);
                assert!(old.scene.slices.is_empty());
                assert_eq!((lods.history.slices, lods.history.slice_quads), (1, 1));
                lods.get_mut(&KEY).unwrap().shown = Some(now);
                lods.sync_slices(KEY);
                assert_eq!(lods.slices[&target].shown, Some(now));
                let mut out = Vec::new();
                lods.visible(
                    DVec3::new(0., 3., 0.),
                    &Frustum::boxed(Vec3::splat(-1000.), Vec3::splat(1000.)),
                    now + FADE,
                    &mut out,
                );
                let shown = out.iter().find(|v| v.key == target).unwrap();
                assert_eq!(shown.origin[1], (after - 3) as f32);
                assert!(lods.same_active_slice(target, &piece));
            }
        }
    }

    #[test]
    fn maxless_identical_gpu_geometry_moves_only_after_an_authorized_result() {
        let now = Instant::now();
        for hidden in [false, true] {
            for dy in [0, 640, -640] {
                let key = DrawKey { tile: KEY, dy };
                let mut lods = Tiles::default();
                lods.history.enable();
                let mut original = tile(17, now);
                original.bounds.min.y = 50.;
                original.bounds.max.y = 51.;
                if dy == 0 {
                    lods.insert(KEY, original);
                } else {
                    lods.vertical.insert(key, original);
                }
                lods.history.record(key, &quad(50));
                lods.retain_scene(128, (0, 0), now, 2, 192);
                lods.retained.as_mut().unwrap().visible = !hidden;
                let view = Frustum::boxed(Vec3::splat(-1200.), Vec3::splat(1200.));
                let eye = DVec3::new(0.5, -64., 0.5);
                let visible = |t: &Tiles<u32>| {
                    let mut out = Vec::new();
                    t.visible(eye, &view, now, &mut out);
                    out
                };
                assert_eq!(lods.get_drawn(&key).is_none(), hidden);
                assert_eq!(visible(&lods).len(), usize::from(!hidden));
                let mut edited = quad(-78);
                edited.translucent[1].light = 3;
                assert!(!lods.claim(key, &edited));
                assert!(!lods.claim(key, &quad(-77)));
                let mut changed = quad(-78);
                changed.solid[3].color = 1;
                assert!(!lods.claim(key, &changed));
                assert!(lods.claim(key, &quad(-78)));
                assert_eq!(visible(&lods).len(), 1);
                let mut old = lods.retained.take().unwrap();
                assert_eq!(old.confirmed.contains(&key), !hidden);
                for draw in old.confirmed.drain() {
                    lods.transfer(&mut old.scene, draw, old.shift);
                }
                assert_eq!(old.scene.values().count(), 0);
                let reused = lods.get_drawn(&key).unwrap();
                assert_eq!(reused.cull_slot, 17);
                assert_eq!(*reused.mesh, 17);
                assert_eq!(reused.bounds.min.y, -78.);
                assert_eq!(reused.gpu_y(), -128);
                assert_eq!(visible(&lods)[0].origin[1], (dy - 64) as f32);
                assert_eq!(lods.history.reused, 1);
                assert_eq!(lods.history.quads, 2);
                assert!(lods.already_drawn(key, &quad(-78)));
                assert!(!lods.already_drawn(key, &quad(50)));
                assert!(!lods.already_drawn(key, &edited));
                assert!(!lods.already_drawn(key, &changed));
                lods.retain_scene(-128, (0, 0), now, 2, 192);
                assert!(lods.claim(key, &quad(50)));
                lods.forget_reuse(key);
                assert!(lods.retained.as_ref().unwrap().confirmed.is_empty());
            }
        }
    }
}
