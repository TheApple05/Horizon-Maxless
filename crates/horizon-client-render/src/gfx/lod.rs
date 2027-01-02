//! Far meshes share the terrain arenas and passes, with their actual bounds
//! rather than the 16³ boxes used by the near-section residency walk.
use super::{Cull, Frustum, Renderer, SectionGpu, ShadowCull};
use crate::{
    fast_hash::{FxHashMap, FxHashSet},
    lod::{MAX_LEVEL, TileKey},
    mesher::SectionMesh,
};
use glam::{DVec3, Vec3};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

mod cells;
mod handoff;
#[cfg(all(test, any(target_os = "linux", target_os = "windows")))]
mod pressure;
mod vertical;
pub(super) use cells::Tiles;

/// Finished tile meshes not uploaded yet, the tiles they replace (removed
/// once every mesh is in) and the columns they leave out.
#[derive(Default)]
pub(super) struct Pending {
    meshes: FxHashMap<TileKey, SectionMesh>,
    /// The order they go up in: as handed over (`Lod::update`: finer tiles
    /// first, so no tile clipped around a finer one is drawn before it).
    order: VecDeque<TileKey>,
    removed: FxHashSet<TileKey>,
    cutout: Option<FxHashSet<(i32, i32)>>,
}

fn defer_retired_meshes(retired: Vec<SectionMesh>) {
    if !retired.is_empty() {
        crate::background_free::defer(retired);
    }
}

pub(super) fn defer_pending(pending: Option<Pending>) {
    if let Some(pending) = pending {
        crate::background_free::defer(pending);
    }
}

impl Pending {
    /// Takes in the next job, with the same result as applying both in
    /// turn: newer meshes replace waiting ones, tiles meshed again are not
    /// removed, and tiles removed now drop their waiting meshes.
    ///
    /// Retired CPU-side meshes are deferred onto [`crate::background_free`] in
    /// a single batch so render-thread calls avoid allocator decommit stalls
    /// without saturating the bounded drop queue.
    fn add(
        &mut self,
        meshes: Vec<(TileKey, SectionMesh)>,
        removed: Vec<TileKey>,
        cutout: Option<FxHashSet<(i32, i32)>>,
    ) {
        let retired = self.add_retiring(meshes, removed, cutout);
        defer_retired_meshes(retired);
    }

    fn add_retiring(
        &mut self,
        meshes: Vec<(TileKey, SectionMesh)>,
        removed: Vec<TileKey>,
        cutout: Option<FxHashSet<(i32, i32)>>,
    ) -> Vec<SectionMesh> {
        let mut retired = Vec::new();
        for (key, mesh) in meshes {
            self.removed.remove(&key);
            if let Some(old) = self.meshes.insert(key, mesh) {
                retired.push(old);
            } else {
                self.order.push_back(key);
            }
        }
        for key in removed {
            if let Some(old) = self.meshes.remove(&key) {
                retired.push(old);
            }
            self.removed.insert(key);
        }
        if cutout.is_some() {
            self.cutout = cutout;
        }
        retired
    }

    /// Pops the next queued tile in submission order, skipping keys whose
    /// waiting mesh was cancelled by a later removal.
    fn pop_next(&mut self) -> Option<(TileKey, SectionMesh)> {
        while let Some(key) = self.order.pop_front() {
            if let Some(mesh) = self.meshes.remove(&key) {
                return Some((key, mesh));
            }
        }
        None
    }
}

/// Tracks resident tiles needing per-frame or end-of-batch work so calm frames
/// (`Renderer::upload_lods`) run in O(1) instead of scanning every resident tile.
#[derive(Default)]
pub(super) struct LodTracker {
    /// Resident tiles with `tile.dying.is_some()`.
    dying: FxHashSet<TileKey>,
    /// Resident tiles with `tile.previous.is_some()`.
    previous: FxHashSet<TileKey>,
    /// Resident tiles with `tile.shown.is_none()`.
    unshown: FxHashSet<TileKey>,
}

fn ancestors_of<'a>(keys: impl IntoIterator<Item = &'a TileKey>) -> FxHashSet<TileKey> {
    let mut above = FxHashSet::default();
    for &key in keys {
        let mut key = key;
        while key.level < MAX_LEVEL && above.insert(key.parent()) {
            key = key.parent();
        }
    }
    above
}

/// Whether `key` equals, is an ancestor of, or descends from any tile in `set`
/// (where `above` holds every strict ancestor of every tile in `set`).
fn overlaps_set(key: TileKey, set: &FxHashSet<TileKey>, above: &FxHashSet<TileKey>) -> bool {
    if set.contains(&key) || above.contains(&key) {
        return true;
    }
    let mut ancestor = key;
    (key.level..MAX_LEVEL).any(|_| {
        ancestor = ancestor.parent();
        set.contains(&ancestor)
    })
}

/// Chunk columns newly taken by near terrain in a pending batch, with a tight
/// block bounding box to reject non-overlapping far tiles in O(1).
#[derive(Default)]
struct TakenColumns {
    columns: Vec<(i32, i32)>,
    bounds: Option<[i32; 4]>,
}

impl TakenColumns {
    fn new(cutout: Option<&FxHashSet<(i32, i32)>>, current: &FxHashSet<(i32, i32)>) -> Self {
        let mut columns = Vec::new();
        let mut bounds: Option<[i32; 4]> = None;
        if let Some(cutout) = cutout {
            for &(cx, cz) in cutout {
                if !current.contains(&(cx, cz)) {
                    columns.push((cx, cz));
                    let x = cx * 16;
                    let z = cz * 16;
                    bounds = Some(match bounds {
                        None => [x, z, x, z],
                        Some([x0, z0, x1, z1]) => [x0.min(x), z0.min(z), x1.max(x), z1.max(z)],
                    });
                }
            }
        }
        Self { columns, bounds }
    }

    fn overlaps(
        &self,
        key: TileKey,
        cutout: Option<&FxHashSet<(i32, i32)>>,
        current: &FxHashSet<(i32, i32)>,
    ) -> bool {
        let Some([bx0, bz0, bx1, bz1]) = self.bounds else {
            return false;
        };
        let [x, _, z] = key.origin();
        let size = key.size();
        if bx1 < x || bx0 >= x + size || bz1 < z || bz0 >= z + size {
            return false;
        }
        if key.level == 0 {
            return cutout.is_some_and(|c| c.contains(&(key.x, key.z)))
                && !current.contains(&(key.x, key.z));
        }
        self.columns.iter().any(|&(cx, cz)| {
            (x..x + size).contains(&(cx * 16)) && (z..z + size).contains(&(cz * 16))
        })
    }
}

impl LodTracker {
    /// Whether removed or replaced tiles are still fading out before
    /// `upload_lods` drops them (`dying` or `previous`).
    pub(super) fn has_fading(&self) -> bool {
        !self.dying.is_empty() || !self.previous.is_empty()
    }

    /// Gives back the capacity a larger far view grew the sets to but the
    /// tiles that left no longer use (`Renderer::release_settled_memory`,
    /// #19332).
    pub(super) fn shrink_to_fit(&mut self) {
        self.dying.shrink_to_fit();
        self.previous.shrink_to_fit();
        self.unshown.shrink_to_fit();
    }

    pub(super) fn clear(&mut self) {
        self.dying.clear();
        self.previous.clear();
        self.unshown.clear();
    }

    fn remove(&mut self, key: &TileKey) {
        self.dying.remove(key);
        self.previous.remove(key);
        self.unshown.remove(key);
    }

    fn record_uploaded(&mut self, key: TileKey, shown: bool, has_previous: bool) {
        self.dying.remove(&key);
        if shown {
            self.unshown.remove(&key);
        } else {
            self.unshown.insert(key);
        }
        if has_previous {
            self.previous.insert(key);
        } else {
            self.previous.remove(&key);
        }
    }

    fn mark_dying(&mut self, key: TileKey) {
        self.dying.insert(key);
    }

    fn collect_faded<M>(&self, lods: &Tiles<M>, start: Instant) -> Vec<TileKey> {
        if self.dying.is_empty() {
            return Vec::new();
        }
        self.dying
            .iter()
            .copied()
            .filter(|key| {
                lods.get(key).is_some_and(|tile| {
                    tile.dying
                        .is_some_and(|d| start.saturating_duration_since(d) >= FADE)
                })
            })
            .collect()
    }

    fn expire_previous<M>(&mut self, lods: &mut Tiles<M>, start: Instant) -> Vec<M> {
        if self.previous.is_empty() {
            return Vec::new();
        }
        let mut expired = Vec::new();
        self.previous.retain(|key| {
            let Some(tile) = lods.get_mut(key) else {
                return false;
            };
            let Some(previous) = &tile.previous else {
                return false;
            };
            if previous
                .since
                .is_some_and(|since| start.saturating_duration_since(since) >= FADE)
            {
                expired.push(tile.previous.take().unwrap().mesh);
                return false;
            }
            true
        });
        expired
    }

    /// Completes a drained `Pending` batch using only the tracked sets and
    /// `removed`, skipping all full-map scans of `lods` and skipping
    /// `replaced`/`kept`/`above` construction whenever `removed` is empty.
    fn finish_batch<M>(
        &mut self,
        lods: &mut Tiles<M>,
        removed: FxHashSet<TileKey>,
        pending_cutout: Option<&FxHashSet<(i32, i32)>>,
        current_cutout: &FxHashSet<(i32, i32)>,
        start: Instant,
    ) {
        let unshown = std::mem::take(&mut self.unshown);
        let whole = start.checked_sub(FADE).unwrap_or(start);

        if !unshown.is_empty() {
            // A tile fades in over the ones it replaces. One over nothing
            // shows whole: its hidden chunks would open holes to the sky
            // or the sea bed (dark patches, as far terrain first loads).
            let replaced: FxHashSet<TileKey> = if removed.is_empty() {
                FxHashSet::default()
            } else {
                removed
                    .iter()
                    .copied()
                    .filter(|key| lods.get(key).is_some())
                    .collect()
            };
            if replaced.is_empty() {
                for &key in &unshown {
                    if let Some(tile) = lods.get_mut(&key) {
                        tile.shown = Some(whole);
                    }
                }
            } else {
                let above_replaced = ancestors_of(&replaced);
                for &key in &unshown {
                    if let Some(tile) = lods.get_mut(&key) {
                        let shown = if overlaps_set(key, &replaced, &above_replaced) {
                            start
                        } else {
                            whole
                        };
                        tile.shown = Some(shown);
                    }
                }
            }
        }

        for &key in &self.previous {
            if let Some(previous) = lods.get_mut(&key).and_then(|tile| tile.previous.as_mut()) {
                previous.since.get_or_insert(start);
            }
        }

        if !removed.is_empty() {
            let newly_dying: Vec<TileKey> = removed
                .into_iter()
                .filter(|key| lods.get(key).is_some_and(|tile| tile.dying.is_none()))
                .collect();
            if !newly_dying.is_empty() {
                // A removed tile no new tile overlaps, and no near chunk takes
                // a column of, leaves the plan (out of range): it fades out.
                // Over near chunks fading in it stays whole: two patterns
                // fading at once left holes between them.
                // Two tiles overlap when one is the other or its ancestor:
                // `kept` holds the new tiles and the near chunks' columns
                // (level 0), `above` their ancestors.
                let mut kept = unshown;
                let cut = pending_cutout.unwrap_or(current_cutout);
                kept.extend(cut.iter().map(|&(x, z)| TileKey { x, z, level: 0 }));
                let above = ancestors_of(&kept);
                for key in newly_dying {
                    let alone = !overlaps_set(key, &kept, &above);
                    if let Some(tile) = lods.get_mut(&key)
                        && tile.dying.is_none()
                    {
                        tile.dying = Some(start);
                        tile.alone = alone;
                        self.mark_dying(key);
                    }
                }
            }
        }
    }
}

/// Small, its meshes boxed: the visible cells' walk is memory bound.
#[cfg_attr(test, derive(Clone, Debug, PartialEq))]
pub(super) struct Tile<M = SectionGpu> {
    pub mesh: Box<M>,
    bounds: Bounds,
    // A shore and a floating island can share a single draw. The water
    // has its own index range, so it can hand off before the island.
    translucent_y: Option<[f32; 2]>,
    /// When it began to fade in; none while the rest of its job uploads.
    shown: Option<Instant>,
    /// When its replacements began to fade in; it goes once they have.
    dying: Option<Instant>,
    /// Dying with nothing to replace it (out of range): it fades out.
    alone: bool,
    /// Its mesh before near chunks took some of its columns, drawn in its
    /// place until they have faded in (from the job's end, the instant), so
    /// no hole shows through them.
    previous: Option<Box<StandIn<M>>>,
    /// Its slot in occlusion culling's results (`cull::TILE`), kept while
    /// meshes of the same tile replace one another.
    pub cull_slot: u32,
}

#[cfg_attr(test, derive(Clone, Debug, PartialEq))]
struct StandIn<M> {
    mesh: M,
    bounds: Bounds,
    translucent_y: Option<[f32; 2]>,
    since: Option<Instant>,
}

fn translucent_y(mesh: &SectionMesh) -> Option<[f32; 2]> {
    let mut heights = mesh.translucent.iter().map(|v| v.pos[1]);
    let y = heights.next()?;
    Some(heights.fold([y, y], |[lo, hi], y| [lo.min(y), hi.max(y)]))
}

/// How long a tile takes to fade in over the ones it replaces.
pub(super) const FADE: Duration = Duration::from_millis(600);

// An entire altitude window shares one screen-space mask, including water
// and the surfaces behind the first hit (terrain.wgsl's window_hidden).
// Sections normally use level 0. Use their spare level 1 to keep the
// 1/32768 UV step exact in f32, and expand it in the vertex shader.
const WINDOW_LEVEL: u8 = 23;
const _: () = assert!(MAX_LEVEL < WINDOW_LEVEL);
fn window_level(key: DrawKey) -> u8 {
    if key.section { 1 } else { WINDOW_LEVEL }
}

/// A tile or section fading in: 0 drawn whole, else 1 + `level` * 129 +
/// `shown`, `shown` 1 to 63 sixty-fourths of `FADE` (`fade_out_code`: 65 to
/// 128, fading out). Chunk by chunk (columns of its own grid, wider for
/// coarse tiles: 2^`level` blocks), each starting in turn over the first half
/// and fading over the second, as a fine ordered pattern fixed to the terrain
/// (terrain.wgsl's `faded`). It is drawn a hair toward the camera, the newest
/// most, over the solid tiles it replaces, which stay until it is whole
/// (`upload_lods`): no pixel fought over, no hole. None: nothing to draw yet.
pub(super) fn fade_code(shown: Option<Instant>, level: u8, now: Instant) -> Option<u32> {
    let faded = now.saturating_duration_since(shown?).as_secs_f32() / FADE.as_secs_f32();
    let shown = (faded * 64.0) as u32 + 1;
    Some(if shown >= 64 {
        0
    } else {
        1 + u32::from(level) * 129 + shown
    })
}
/// A section past the render distance that far terrain is coming in under:
/// whole, a fading-out code at its start (terrain.wgsl's `fade_depth` draws
/// leaving sections in front of far terrain).
pub(super) const HELD: u32 = 1 + 64;
/// `fade_code` for one leaving since `since`, chunk by chunk as it came, over
/// what stays behind it; once `FADE` has passed it draws nothing.
pub(super) fn fade_out_code(since: Instant, level: u8, now: Instant) -> u32 {
    let faded = now.saturating_duration_since(since).as_secs_f32() / FADE.as_secs_f32();
    1 + u32::from(level) * 129 + 64 + ((faded * 64.0) as u32 + 1).min(64)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    min: Vec3,
    max: Vec3,
}

impl Bounds {
    fn include(&mut self, other: Self) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }

    fn mesh(mesh: &SectionMesh) -> Option<Self> {
        let [min, max] = mesh.bounds?;
        Some(Self { min, max })
    }

    /// Whether the tile's box at the camera-relative `origin` meets the shadow camera's `cull`.
    fn shadow_hits(self, origin: Vec3, cull: &ShadowCull) -> bool {
        cull.intersects(origin + self.min, origin + self.max)
    }

    /// In view: the plan alone decides which tiles are in range (a circle),
    /// so a tile leaving it fades out (`upload_lods`). Cut here at the range,
    /// tiles popped out as the player moved, before the plan dropped them.
    #[inline]
    fn visible(self, origin: DVec3, frustum: &Frustum) -> Option<u64> {
        let min = origin + self.min.as_dvec3();
        let max = origin + self.max.as_dvec3();
        if !frustum.intersects(min.as_vec3(), max.as_vec3()) {
            return None;
        }
        Some(((min + max) * 0.5).length_squared().to_bits())
    }
}

/// A tile's instance: like a section's, with the UV step of merged faces.
/// A fading tile's step is negated past its `fade_code`, which the shaders
/// read back as the whole part (they take the step as `fract(abs(w))`).
pub(super) fn instance(origin: [f32; 3], fade: u32) -> [f32; 4] {
    let step = 1.0 / crate::mesher::TILED_UV_STEPS;
    [
        origin[0],
        origin[1],
        origin[2],
        if fade == 0 {
            step
        } else {
            -(fade as f32 + step)
        },
    ]
}

/// A resident mesh and its translation in the active world's coordinates.
/// Only the zero-offset layer participates in coverage and replacements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct DrawKey {
    pub tile: TileKey,
    pub dy: i32,
    /// Only set on the draw list while two coordinate frames overlap.
    /// Both maps can contain exactly the same tile and donor offset.
    incoming: bool,
    /// A full-detail section that left the playable height range. Its
    /// vertices and UVs still use the section layout, even at dy == 0.
    pub(super) section: bool,
    /// A donor kept in the original frame after flying into a new band.
    /// Its rebased height can be zero or coincide with an original donor.
    carried: bool,
}

impl From<TileKey> for DrawKey {
    fn from(tile: TileKey) -> Self {
        Self {
            tile,
            dy: 0,
            incoming: false,
            section: false,
            carried: false,
        }
    }
}

impl DrawKey {
    pub(super) fn eye(self, camera: DVec3, retained: DVec3) -> DVec3 {
        if self.incoming { camera } else { retained }
    }

    fn resident(self) -> Self {
        Self {
            incoming: false,
            ..self
        }
    }

    pub fn origin(self) -> [i32; 3] {
        let [x, _, z] = self.tile.origin();
        [x, self.dy, z]
    }
}

pub(super) struct Visible {
    pub key: DrawKey,
    /// Dense index for this frame's vertical pass. Other draws use the
    /// ordinary coordinate lookup, including any index beyond this range.
    vertical_slot: u16,
    pub distance: u64,
    pub origin: [f32; 3],
    pub fade: u32,
    /// Replaced, standing until its replacements are whole: its water goes
    /// after theirs (`Renderer::render`'s water tiers), so depth leaves it only
    /// where they have none yet.
    pub old: bool,
    /// Allowed by the handoff and then intersected with what the solid
    /// pass finds on the actual mesh, including stand-ins.
    pub translucent: bool,
}

impl Visible {
    pub(super) fn instance(&self) -> [f32; 4] {
        if self.key.section {
            super::section_instance(self.origin, self.fade, 1.0)
        } else {
            instance(self.origin, self.fade)
        }
    }
}

impl Tile {
    /// Both the donor and its replacement can need a sprite this tick.
    pub fn animated_layers(&self) -> impl Iterator<Item = u16> + '_ {
        self.mesh
            .animated_layers
            .iter()
            .chain(
                self.previous
                    .iter()
                    .flat_map(|old| old.mesh.animated_layers.iter()),
            )
            .copied()
    }

    /// The mesh drawn this frame: the previous one while it stands in.
    pub fn drawn(&self) -> &SectionGpu {
        self.previous.as_deref().map_or(&self.mesh, |p| &p.mesh)
    }
    pub fn drawn_mut(&mut self) -> &mut SectionGpu {
        match self.previous.as_deref_mut() {
            Some(p) => &mut p.mesh,
            None => &mut self.mesh,
        }
    }
    /// Whether either mesh it holds is in the compact layout: a stand-in drawn in its place can
    /// hide a compact replacement (`Renderer::follow_packed_layout`).
    pub fn holds_packed(&self) -> bool {
        self.mesh.packed || self.previous.as_ref().is_some_and(|p| p.mesh.packed)
    }
    /// Both meshes it holds in the arena: its own and the stand-in, if any.
    pub fn meshes_mut(&mut self) -> impl Iterator<Item = &mut SectionGpu> {
        std::iter::once(&mut *self.mesh).chain(self.previous.as_deref_mut().map(|p| &mut p.mesh))
    }
}

impl<M> Tile<M> {
    /// The draw and the visibility test must select the same geometry.
    /// A held island and its replacement can have disjoint height ranges.
    fn drawn_bounds(&self) -> Bounds {
        self.previous
            .as_deref()
            .map_or(self.bounds, |old| old.bounds)
    }

    fn drawn_translucent(&self) -> Option<Bounds> {
        let (mut bounds, [lo, hi]) = match &self.previous {
            Some(prior) => (prior.bounds, prior.translucent_y?),
            None => (self.bounds, self.translucent_y?),
        };
        bounds.min.y = lo;
        bounds.max.y = hi;
        Some(bounds)
    }

    /// The box occlusion culling tests (`cull::Cull`), around its origin: its
    /// mesh's bounds grown by a block, while that mesh is the one drawn
    /// whole (no stand-in, no fade). A fading tile's dither moves its depth
    /// toward the camera (terrain.wgsl's `fade_depth`), out of the box.
    pub fn cull_bounds(&self, fade: u32) -> Option<[[f32; 3]; 2]> {
        (fade == 0 && self.previous.is_none()).then(|| {
            [
                (self.bounds.min - 1.0).to_array(),
                (self.bounds.max + 1.0).to_array(),
            ]
        })
    }

    #[inline]
    fn visible(
        &self,
        key: DrawKey,
        camera: DVec3,
        frustum: &Frustum,
        now: Instant,
        whole: Option<Instant>,
    ) -> Option<Visible> {
        if self.shown.is_none() && (!self.alone || self.dying.is_none()) {
            return None;
        }
        let origin = DVec3::from(key.origin().map(f64::from)) - camera;
        let distance = self.drawn_bounds().visible(origin, frustum)?;
        let fade = match self.dying {
            Some(since) if self.alone => fade_out_code(since, key.tile.level, now),
            // Past FADE the code is always zero. Compare against one
            // cutoff per frame instead of converting every age to seconds.
            _ if self.shown <= whole => 0,
            _ => fade_code(self.shown, key.tile.level, now)?,
        };
        Some(Visible {
            key,
            vertical_slot: u16::MAX,
            distance,
            origin: origin.as_vec3().to_array(),
            fade,
            old: self.dying.is_some() || self.previous.is_some(),
            translucent: true,
        })
    }

    /// The tile as a solid shadow caster within the shadow camera's box, with
    /// the same camera-relative origin and drawable state as `visible`.
    pub fn shadow_caster(
        &self,
        key: DrawKey,
        camera: DVec3,
        cull: &ShadowCull,
        now: Instant,
    ) -> Option<Visible> {
        let fade = match self.dying {
            Some(since) if self.alone => fade_out_code(since, key.tile.level, now),
            _ => fade_code(self.shown, key.tile.level, now)?,
        };
        let origin = DVec3::from(key.origin().map(f64::from)) - camera;
        let bounds = self.drawn_bounds();
        if !bounds.shadow_hits(origin.as_vec3(), cull) {
            return None;
        }
        Some(Visible {
            key,
            vertical_slot: u16::MAX,
            distance: 0,
            origin: origin.as_vec3().to_array(),
            fade,
            old: self.dying.is_some() || self.previous.is_some(),
            translucent: false,
        })
    }
}

impl Renderer {
    fn allocate_lod_cull_slot(&mut self) -> u32 {
        self.lod_cull_free.pop().unwrap_or_else(|| {
            self.lod_cull_next += 1;
            self.lod_cull_next - 1
        })
    }

    /// A tile meshed again (finer detail) takes its place at once, but for
    /// one meshed around near chunks or finer tiles that are new (`keep`):
    /// its old mesh stands in while they fade in. A new one waits for the rest of its job
    /// (`upload_lods`), then fades in.
    pub fn upload_lod(&mut self, key: TileKey, mesh: &SectionMesh, keep: bool) {
        self.try_upload_lod(key, mesh, keep);
    }

    fn try_upload_lod(&mut self, key: TileKey, mesh: &SectionMesh, keep: bool) -> bool {
        let bounds =
            Bounds::mesh(mesh).filter(|_| mesh.solid.len() >= 4 || mesh.translucent.len() >= 4);
        let old = self.lods.remove(&key);
        let mut uploaded = None;
        if bounds.is_some() {
            let ready = match &old {
                // These cases return the current mesh's ranges before writing the replacement.
                Some(tile) if !keep || tile.previous.is_some() || tile.dying.is_some() => {
                    self.prepare_replacement(&tile.mesh, mesh)
                }
                _ => {
                    uploaded = self.upload_mesh(mesh, crate::mesher::TILED_UV_STEPS as u16);
                    uploaded.is_some()
                }
            };
            if !ready {
                if let Some(tile) = old {
                    self.lods.insert(key, tile);
                }
                return false;
            }
        }
        let old_slot = old.as_ref().map(|tile| tile.cull_slot);
        let (shown, previous) = match old {
            Some(old) if old.dying.is_none() => match old.previous {
                Some(previous) => {
                    self.release_mesh(*old.mesh);
                    (old.shown, Some(previous))
                }
                None if keep => (
                    old.shown,
                    Some(Box::new(StandIn {
                        mesh: *old.mesh,
                        bounds: old.bounds,
                        translucent_y: old.translucent_y,
                        since: None,
                    })),
                ),
                None => {
                    self.release_mesh(*old.mesh);
                    (old.shown, None)
                }
            },
            Some(old) => {
                self.release_tile(old);
                (None, None)
            }
            None => (None, None),
        };
        if let Some(copies) = &mut self.capture_copies {
            copies.tile(key.into(), mesh);
        }
        match bounds {
            Some(bounds) => {
                let translucent_y = translucent_y(mesh);
                let mesh = uploaded.unwrap_or_else(|| {
                    self.upload_mesh(mesh, crate::mesher::TILED_UV_STEPS as u16)
                        .expect("prepared LOD replacement")
                });
                let cull_slot = old_slot.unwrap_or_else(|| self.allocate_lod_cull_slot());
                self.lod_tracker
                    .record_uploaded(key, shown.is_some(), previous.is_some());
                self.lods.insert(
                    key,
                    Tile {
                        mesh: Box::new(mesh),
                        bounds,
                        translucent_y,
                        shown,
                        dying: None,
                        alone: false,
                        previous,
                        cull_slot,
                    },
                );
            }
            None => {
                self.lod_tracker.remove(&key);
                if let Some(previous) = previous {
                    self.release_mesh(previous.mesh);
                }
                self.lod_cull_free.extend(old_slot);
            }
        }
        true
    }

    fn release_tile(&mut self, tile: Tile) {
        self.release_mesh(*tile.mesh);
        if let Some(previous) = tile.previous {
            self.release_mesh(previous.mesh);
        }
    }

    pub fn remove_lod(&mut self, key: TileKey) {
        if let Some(copies) = &mut self.capture_copies {
            copies.forget_tile(key.into());
        }
        self.lod_tracker.remove(&key);
        if let Some(tile) = self.lods.remove(&key) {
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
        }
    }

    pub fn clear_lods(&mut self) {
        self.clear_distant_islands();
        self.clear_lod_meshes();
    }

    fn clear_lod_meshes(&mut self) {
        self.reclaim_window_sections(usize::MAX);
        self.reclaim_lod_tiles(usize::MAX);
        if let Some(copies) = &mut self.capture_copies {
            copies.clear_tiles();
        }
        for tile in std::mem::take(&mut self.lods).into_tiles() {
            self.release_tile(tile);
        }
        self.lod_cull_free.clear();
        self.lod_cull_next = 0;
        self.reset_lod_batches();
    }

    fn reset_lod_batches(&mut self) {
        defer_pending(self.lod_pending.take());
        self.lod_tracker.clear();
        self.set_lod_cutout(Default::default());
        // No far terrain left to fade out over. Drained after `set_lod_cutout`, which
        // moves the sections far terrain still held (`lod_retiring`) onto this list:
        // `release_left` runs only from `upload_lods`, and the game stops calling that
        // once far terrain is off, so a section left here would draw its unloaded
        // column past the render distance for the rest of the renderer's life.
        for (key, since) in std::mem::take(&mut self.lod_leaving) {
            if self
                .sections
                .find(key)
                .is_some_and(|s| s.leaving == Some(since))
            {
                self.release_section(key);
            }
        }
    }

    /// Queues a finished mesh job (`Lod::update`, `Lod::removed`,
    /// `Lod::take_cutout`) for `upload_lods`, joining one still uploading
    /// (`Pending::add`).
    pub fn queue_lods(
        &mut self,
        meshes: Vec<(TileKey, SectionMesh)>,
        removed: Vec<TileKey>,
        cutout: Option<FxHashSet<(i32, i32)>>,
    ) {
        if meshes.is_empty() && removed.is_empty() && cutout.is_none() {
            return;
        }
        self.lod_pending
            .get_or_insert_default()
            .add(meshes, removed, cutout);
    }

    /// Whether queued tile meshes (and the removals joining them) are still
    /// waiting for `upload_lods`, or removed/replaced tiles or retiring
    /// sections are still fading out before they are dropped: a settled
    /// memory release should wait for them too.
    pub fn lod_batch_pending(&self) -> bool {
        self.lod_pending.is_some() || self.lod_tracker.has_fading() || !self.lod_leaving.is_empty()
    }

    /// Uploads queued tile meshes for about `budget` (at least one), then,
    /// once all are in, fades them in over the tiles they replace.
    pub fn upload_lods(&mut self, budget: Duration) {
        let start = Instant::now();
        if self.lod_pending.is_some() {
            // Far tiles fill the arenas too: large translucent pages wait for them.
            self.shrink_gate.wait(start, super::SHRINK_SETTLE);
        }
        self.release_left(start);
        for key in self.lod_tracker.collect_faded(&self.lods, start) {
            self.remove_lod(key);
        }
        for previous in self.lod_tracker.expire_previous(&mut self.lods, start) {
            self.release_mesh(previous);
        }
        let Some(pending) = self.lod_pending.as_ref() else {
            return;
        };
        // The columns near chunks take in this job, and the tiles holding the
        // job's new finer ones: a tile meshed again around them keeps its
        // old mesh until they are in, so no hole shows through them.
        let (around_new, taken) = if pending.meshes.is_empty() {
            (FxHashSet::default(), TakenColumns::default())
        } else {
            let new = pending
                .meshes
                .keys()
                .filter(|key| self.lods.get(key).is_none())
                .chain(self.lod_tracker.unshown.iter());
            let around_new = ancestors_of(new);
            let taken = TakenColumns::new(pending.cutout.as_ref(), &self.lod_cutout);
            (around_new, taken)
        };
        let mut retired = Vec::new();
        while let Some(pending) = &mut self.lod_pending {
            // Keys meshed again keep their place; removed ones are skipped.
            let Some((key, mesh)) = pending.pop_next() else {
                let pending = self.lod_pending.take().expect("pending tiles");
                self.lod_tracker.finish_batch(
                    &mut self.lods,
                    pending.removed,
                    pending.cutout.as_ref(),
                    &self.lod_cutout,
                    start,
                );
                if let Some(cutout) = pending.cutout {
                    self.set_lod_cutout(cutout);
                }
                break;
            };
            let keep = mesh.keep
                || around_new.contains(&key)
                || taken.overlaps(key, pending.cutout.as_ref(), &self.lod_cutout);
            if !self.try_upload_lod(key, &mesh, keep) {
                // Leave the removals and cutout unpublished. Other tiles get a turn first.
                let pending = self.lod_pending.as_mut().expect("pending tiles");
                pending.meshes.insert(key, mesh);
                pending.order.push_back(key);
                break;
            }
            // Only successful uploads relinquish their CPU mesh. A failed
            // allocation still owns its data at the back of the queue.
            retired.push(mesh);
            if start.elapsed() >= budget {
                break;
            }
        }
        defer_retired_meshes(retired);
    }

    /// The tiles drawn for good, not fading out (`render-capture`).
    pub(super) fn standing_lods(&self) -> FxHashSet<DrawKey> {
        self.lods
            .draw_tiles()
            .filter(|(_, tile)| tile.dying.is_none())
            .map(|(key, _)| key)
            .collect()
    }

    /// The chunk columns the resident tiles now leave out (`Lod::take_cutout`).
    /// Removed sections they no longer leave out are released.
    pub fn set_lod_cutout(&mut self, cutout: crate::fast_hash::FxHashSet<(i32, i32)>) {
        self.lod_cutout = cutout;
        let released: Vec<_> = self
            .lod_retiring
            .iter()
            .copied()
            .filter(|key| !self.lod_cutout.contains(&(key.0, key.2)))
            .collect();
        for key in released {
            self.lod_retiring.remove(&key);
            self.leave_section(key);
        }
    }
}

#[cfg(test)]
mod tests;
