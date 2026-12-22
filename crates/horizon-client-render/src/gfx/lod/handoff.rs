//! Continue displaying exactly one confirmed far scene through a short
//! vertical handoff. The new quadtree and the new donor map upload in
//! the background, with their own cull slots. No CPU resampling or GPU
//! vertex copies are needed to keep the previous scene on screen.
use super::{DVec3, DrawKey, Duration, FxHashSet, Instant, Renderer, Tiles};
use crate::gfx::TerrainVertex;

// Include both the main mesh and any stand-in, packed or unpacked, in
// the extra vertex allowance. Page slack and external indices are extra.
const ARENA_BYTES: u64 = 128 * 1024 * 1024;
const TILES: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(6);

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
    since: Instant,
    quads: u64,
    bytes: u64,
}

impl<M> Retained<M> {
    pub(super) fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= TIMEOUT
    }

    fn valid(&self, center: (i32, i32), now: Instant) -> bool {
        self.center.0.abs_diff(center.0) <= 1
            && self.center.1.abs_diff(center.1) <= 1
            && !self.expired(now)
    }

    fn follow(&mut self, delta: i32, center: (i32, i32), now: Instant) -> bool {
        if !self.valid(center, now) {
            return false;
        }
        let shift = self.shift + delta;
        if shift.unsigned_abs() > 256 {
            return false;
        }
        // Never renew the lifetime or attach a second old scene.
        self.confirmed.clear();
        self.shift = shift;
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
        self.retained = Some(Box::new(Retained {
            scene,
            visible: true,
            shared: false,
            confirmed: Default::default(),
            center,
            shift,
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
            for key in old.confirmed.drain() {
                self.lods.transfer(&mut old.scene, key, old.shift);
            }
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

    fn far_scene_cost(&self) -> Option<(u64, u64)> {
        let mut bytes = 0u64;
        let mut quads = 0u64;
        for (index, (_, tile)) in self.lods.active_tiles().enumerate() {
            if index >= TILES {
                return None;
            }
            let mesh = tile.drawn();
            if tile.shown.is_some() {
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
        let Some((quads, bytes)) = self.far_scene_cost() else {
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
        for (&key, tile) in old.scene.iter() {
            if tile.shown.is_none()
                || tile.previous.is_some()
                || tile.dying.is_some()
                || !allowed(key, [tile.bounds.min.y, tile.bounds.max.y])
            {
                rejected.push(key);
            } else {
                let gpu = &tile.mesh;
                bytes = bytes.saturating_add(vertex_bytes(gpu));
                quads += u64::from(gpu.solid) + u64::from(gpu.translucent);
            }
        }
        if quads == 0 {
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
        for key in rejected {
            old.scene.history.forget(key.into());
            if let Some(tile) = old.scene.remove(&key) {
                self.lod_cull_free.push(tile.cull_slot);
                self.release_tile(tile);
            }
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
        if let Some(mut previous) = self.lods.retained.take() {
            if previous.visible && !previous.shared && previous.follow(delta, center, now) {
                let partial = std::mem::take(&mut self.lods);
                self.free_far_scene(partial);
                self.lods.history = previous.scene.history.next();
                self.lods.retained = Some(previous);
                self.reset_lod_batches();
                return;
            }
            self.free_far_scene(previous.scene);
        }
        let Some((quads, bytes)) = self.far_scene_cost() else {
            self.clear_lods();
            return;
        };
        self.lods.retain_scene(delta, center, now, quads, bytes);
        self.reset_lod_batches();
    }

    /// Switch both terrain groups together. Expiry is independent of
    /// successful sampling, so a permanently missing tile cannot pin memory.
    pub fn present_lods(&mut self, camera: [f64; 3], ready: bool) {
        let Some(old) = &self.lods.retained else {
            return;
        };
        let now = Instant::now();
        let center = (
            (camera[0].floor() as i32) >> 4,
            (camera[2].floor() as i32) >> 4,
        );
        if !old.valid(center, now)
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
    fn maxless_rapid_shifts_never_nest_or_renew_the_retained_scene() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        lods.insert(KEY, tile(1, now));
        lods.retain_scene(128, (2, 3), now, 1, 24);
        let old = lods.retained.as_mut().unwrap();
        assert!(old.follow(128, (3, 3), now + Duration::from_secs(2)));
        assert!(!old.follow(128, (3, 3), now + Duration::from_secs(2)));
        assert!(!old.follow(-128, (4, 3), now + Duration::from_secs(2)));
        assert_eq!(old.shift, 256);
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
