//! Group resident fine tiles at upload, not at every draw. Each tile lives in
//! just one map. Tiles at least a cell wide have nothing to share a test with.
use super::{
    Bounds, DVec3, DrawKey, Frustum, FxHashMap, Instant, SectionGpu, Tile, TileKey, Visible,
};

const WIDTH: i32 = 128;
type Coord = (i32, i32);
type Members<M> = FxHashMap<TileKey, Tile<M>>;

fn cell(key: TileKey) -> Option<Coord> {
    (key.size() < WIDTH).then(|| {
        let [x, _, z] = key.origin();
        (x.div_euclid(WIDTH), z.div_euclid(WIDTH))
    })
}

struct Cell<M> {
    tiles: Members<M>,
    bounds: Bounds,
}

impl<M> Cell<M> {
    fn intersects(&self, (x, z): Coord, camera: DVec3, view: &Frustum) -> bool {
        // Bound origins and local offsets separately. Subtract the camera
        // before adding offsets, just like Bounds::visible: even at a clip
        // plane rounding cannot put a member outside this box. A mod's warp
        // need not give nested envelopes, so only test its individual tiles.
        if self.tiles.len() == 1 || view.warp.is_some() {
            return true;
        }
        let first = DVec3::new(f64::from(x * WIDTH), 0.0, f64::from(z * WIDTH));
        let last = first + DVec3::new(WIDTH as f64, 0.0, WIDTH as f64);
        view.intersects(
            (first - camera + self.bounds.min.as_dvec3()).as_vec3(),
            (last - camera + self.bounds.max.as_dvec3()).as_vec3(),
        )
    }
}

pub(in crate::gfx) struct Tiles<M = SectionGpu> {
    coarse: Members<M>,
    fine: FxHashMap<Coord, Cell<M>>,
    /// The bounded set of donor tiles has no overlap with the active
    /// height range. It shares neither cells nor the column fade tracker.
    /// A retained opening can add thousands of sections. Their dense
    /// indices live only from visibility through drawing this frame.
    pub(super) vertical: indexmap::IndexMap<DrawKey, Tile<M>, crate::fast_hash::FxBuild>,
    /// One immutable preceding scene can stand in while this frame is
    /// populating. Its own map never has another retained scene.
    pub(super) retained: Option<Box<super::handoff::Retained<M>>>,
    len: usize,
}

impl<M> Default for Tiles<M> {
    fn default() -> Self {
        Self {
            coarse: Default::default(),
            fine: Default::default(),
            vertical: Default::default(),
            retained: None,
            len: 0,
        }
    }
}

impl<M> Tiles<M> {
    pub(super) fn insert(&mut self, key: TileKey, tile: Tile<M>) {
        let Some(coord) = cell(key) else {
            self.len += usize::from(self.coarse.insert(key, tile).is_none());
            return;
        };
        let group = self.fine.entry(coord).or_insert_with(|| Cell {
            tiles: Default::default(),
            bounds: tile.bounds,
        });
        // Grow until the cell empties. Removing a member or expiring a
        // stand-in can only make the test more conservative.
        group.bounds.include(tile.bounds);
        if let Some(old) = &tile.previous {
            group.bounds.include(old.bounds);
        }
        self.len += usize::from(group.tiles.insert(key, tile).is_none());
    }

    pub(super) fn remove(&mut self, key: &TileKey) -> Option<Tile<M>> {
        let tile = if let Some(coord) = cell(*key) {
            let group = self.fine.get_mut(&coord)?;
            let tile = group.tiles.remove(key)?;
            if group.tiles.is_empty() {
                self.fine.remove(&coord);
            }
            tile
        } else {
            self.coarse.remove(key)?
        };
        self.len -= 1;
        Some(tile)
    }

    pub(in crate::gfx) fn is_empty(&self) -> bool {
        self.base_is_empty() && self.vertical.is_empty() && self.retained.is_none()
    }

    pub(in crate::gfx) fn base_is_empty(&self) -> bool {
        self.len == 0
    }

    pub(in crate::gfx) fn get(&self, key: &TileKey) -> Option<&Tile<M>> {
        match cell(*key) {
            Some(coord) => self.fine.get(&coord)?.tiles.get(key),
            None => self.coarse.get(key),
        }
    }

    pub(in crate::gfx) fn get_mut(&mut self, key: &TileKey) -> Option<&mut Tile<M>> {
        match cell(*key) {
            Some(coord) => self.fine.get_mut(&coord)?.tiles.get_mut(key),
            None => self.coarse.get_mut(key),
        }
    }

    pub(in crate::gfx) fn get_drawn(&self, key: &DrawKey) -> Option<&Tile<M>> {
        if !key.incoming
            && let Some(ref previous) = self.retained
        {
            return previous.scene.get_drawn(key);
        }
        if key.dy == 0 && !key.section && !key.carried {
            self.get(&key.tile)
        } else {
            self.vertical.get(&key.resident())
        }
    }

    /// No upload or removal happens between these two passes. Compaction
    /// updates the mesh in place, so always read its current arena base.
    #[inline]
    pub(in crate::gfx) fn visible_tile(&self, v: &Visible) -> &Tile<M> {
        if v.vertical_slot == u16::MAX {
            return &self[&v.key];
        }
        let scene = match &self.retained {
            Some(old) if !v.key.incoming => &old.scene,
            _ => self,
        };
        let (key, tile) = scene
            .vertical
            .get_index(usize::from(v.vertical_slot))
            .expect("visible vertical tile");
        debug_assert_eq!(*key, v.key.resident());
        tile
    }

    /// The sorted-index updates use the same slots as the solid pass.
    #[inline]
    pub(in crate::gfx) fn visible_tile_mut(&mut self, v: &Visible) -> &mut Tile<M> {
        if v.vertical_slot == u16::MAX {
            return self.get_drawn_mut(&v.key).expect("visible tile");
        }
        let at = usize::from(v.vertical_slot);
        if !v.key.incoming
            && let Some(old) = &mut self.retained
        {
            return &mut old.scene.vertical[at];
        }
        &mut self.vertical[at]
    }

    pub(in crate::gfx) fn get_drawn_mut(&mut self, key: &DrawKey) -> Option<&mut Tile<M>> {
        if !key.incoming
            && let Some(ref mut previous) = self.retained
        {
            return previous.scene.get_drawn_mut(key);
        }
        if key.dy == 0 && !key.section && !key.carried {
            self.get_mut(&key.tile)
        } else {
            self.vertical.get_mut(&key.resident())
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&TileKey, &Tile<M>)> {
        self.coarse
            .iter()
            .chain(self.fine.values().flat_map(|c| &c.tiles))
    }

    pub(super) fn active_len(&self) -> usize {
        self.len + self.vertical.len()
    }

    pub(super) fn active_tiles(&self) -> impl Iterator<Item = (DrawKey, &Tile<M>)> {
        self.iter()
            .map(|(&key, tile)| (key.into(), tile))
            .chain(self.vertical.iter().map(|(&key, tile)| (key, tile)))
    }

    // Memory censuses and compaction include both scenes even before
    // the incoming one starts drawing.
    pub(in crate::gfx) fn draw_tiles(&self) -> impl Iterator<Item = (DrawKey, &Tile<M>)> {
        self.active_tiles().chain(
            self.retained
                .iter()
                .flat_map(|old| old.scene.active_tiles()),
        )
    }

    pub(in crate::gfx) fn values(&self) -> impl Iterator<Item = &Tile<M>> {
        self.draw_tiles().map(|(_, t)| t)
    }

    pub(in crate::gfx) fn values_mut(&mut self) -> impl Iterator<Item = &mut Tile<M>> {
        self.coarse
            .values_mut()
            .chain(self.fine.values_mut().flat_map(|c| c.tiles.values_mut()))
            .chain(self.vertical.values_mut())
            .chain(self.retained.iter_mut().flat_map(|old| {
                let tiles = &mut old.scene;
                tiles
                    .coarse
                    .values_mut()
                    .chain(tiles.fine.values_mut().flat_map(|c| c.tiles.values_mut()))
                    .chain(tiles.vertical.values_mut())
            }))
    }

    pub(super) fn into_tiles(mut self) -> impl Iterator<Item = Tile<M>> {
        let retained = self.retained.take();
        self.into_active()
            .chain(retained.into_iter().flat_map(|old| old.scene.into_active()))
    }

    fn into_active(self) -> impl Iterator<Item = Tile<M>> {
        self.coarse
            .into_values()
            .chain(self.fine.into_values().flat_map(|c| c.tiles.into_values()))
            .chain(self.vertical.into_values())
    }

    /// Gives back the capacity a larger far view grew the maps to but the
    /// tiles that left no longer use (`Renderer::release_settled_memory`,
    /// #19332): the tiles that stay keep theirs.
    pub(in crate::gfx) fn shrink_to_fit(&mut self) {
        self.coarse.shrink_to_fit();
        self.fine.shrink_to_fit();
        self.vertical.shrink_to_fit();
        for cell in self.fine.values_mut() {
            cell.tiles.shrink_to_fit();
        }
    }

    pub(in crate::gfx) fn heap_bytes(&self) -> usize {
        let capacity = self.coarse.capacity()
            + self
                .fine
                .values()
                .map(|c| c.tiles.capacity())
                .sum::<usize>();
        capacity * (size_of::<TileKey>() + size_of::<Tile<M>>() + 1)
            + self.fine.capacity() * (size_of::<Coord>() + size_of::<Cell<M>>() + 1)
            + self.vertical.capacity()
                * (size_of::<DrawKey>() + size_of::<Tile<M>>() + 2 * size_of::<usize>() + 1)
            + self.retained.as_ref().map_or(0, |old| {
                size_of_val(&**old) + old.scene.heap_bytes() + old.draw_bytes()
            })
    }

    pub(in crate::gfx) fn visible(
        &self,
        camera: DVec3,
        view: &Frustum,
        now: Instant,
        out: &mut Vec<Visible>,
    ) {
        if let Some(old) = &self.retained {
            let (scene, eye) = self.presentation(camera);
            let from = out.len();
            scene.visible_active(eye, view, now, out);
            Self::fade_previous(&mut out[from..], old.transition, now);
            self.append_incoming(old, camera, view, now, out);
        } else {
            self.visible_active(camera, view, now, out);
        }
    }

    // A pixel only leaves the old scene once the incoming one has had
    // a full fade to cover it. Apply this before any local coverage fade.
    fn fade_previous(draws: &mut [Visible], since: Option<Instant>, now: Instant) {
        let Some(since) = since else { return };
        let leaving = since + super::FADE;
        for v in draws {
            v.old = true;
            if now >= leaving {
                v.fade = super::fade_out_code(leaving, super::window_level(v.key), now);
            }
        }
    }

    fn append_incoming(
        &self,
        old: &super::handoff::Retained<M>,
        camera: DVec3,
        view: &Frustum,
        now: Instant,
        out: &mut Vec<Visible>,
    ) {
        let Some(since) = old.transition else {
            if old.previewing {
                self.visible_vertical(camera, view, now, out, 0..self.vertical.len(), Some(old));
            }
            return;
        };
        let from = out.len();
        self.visible_active(camera, view, now, out);
        for v in &mut out[from..] {
            v.key.incoming = true;
            if v.fade == 0 && now < since + super::FADE && !(v.key.dy != 0 && old.preview(v.key)) {
                v.fade = super::fade_code(Some(since), super::window_level(v.key), now).unwrap();
            }
        }
    }

    /// Once the old cutout takes on the departing sections it can contain
    /// many more tiles than the new view. Each part sees the same complete
    /// set of possible replacements, independent of camera pitch. Append
    /// in resident order and sort just once with the active tiles.
    pub(in crate::gfx) fn visible_window(
        &self,
        camera: DVec3,
        view: &Frustum,
        now: Instant,
        out: &mut Vec<Visible>,
        resolve: impl Fn(&mut Vec<Visible>) + Sync,
    ) where
        M: Sync,
    {
        debug_assert!(out.is_empty());
        let Some(old) = self
            .retained
            .as_ref()
            .filter(|old| old.scene.vertical.len() >= 8192)
        else {
            self.visible(camera, view, now, out);
            resolve(out);
            return;
        };
        let (scene, eye) = self.presentation(camera);
        let count = scene.vertical.len();
        const STEP: usize = 1024;
        let starts: Vec<_> = (0..count).step_by(STEP).collect();
        crate::par::extend_frame(&starts, true, out, |batch, part| {
            let first = batch[0];
            let end = (first + batch.len() * STEP).min(count);
            if first == 0 {
                scene.visible_primary(eye, view, now, part);
            }
            scene.visible_vertical(eye, view, now, part, first..end, None);
            Self::fade_previous(part, old.transition, now);
            resolve(part);
        });
        // Neither coverage pass changes incoming draws. Keep this order
        // when the incoming tree joins the preview for the two fades.
        self.append_incoming(old, camera, view, now, out);
    }

    fn visible_active(&self, camera: DVec3, view: &Frustum, now: Instant, out: &mut Vec<Visible>) {
        self.visible_primary(camera, view, now, out);
        self.visible_vertical(camera, view, now, out, 0..self.vertical.len(), None);
    }

    fn visible_primary(&self, camera: DVec3, view: &Frustum, now: Instant, out: &mut Vec<Visible>) {
        let whole = now.checked_sub(super::FADE);
        let fine = self.fine.iter().filter_map(|(&coord, group)| {
            group
                .intersects(coord, camera, view)
                .then_some(&group.tiles)
        });
        for tiles in std::iter::once(&self.coarse).chain(fine) {
            for (&key, tile) in tiles {
                if let Some(v) = tile.visible(key.into(), camera, view, now, whole) {
                    out.push(v);
                }
            }
        }
    }

    fn visible_vertical(
        &self,
        camera: DVec3,
        view: &Frustum,
        now: Instant,
        out: &mut Vec<Visible>,
        slots: std::ops::Range<usize>,
        preview: Option<&super::handoff::Retained<M>>,
    ) {
        let whole = now.checked_sub(super::FADE);
        // The cell broad phase assumes y=0. Test each translated mesh at
        // its own origin, even directly above or below full-detail terrain.
        let entries = &self.vertical[slots.clone()];
        for (index, (&key, tile)) in slots.zip(entries) {
            if preview.is_none_or(|old| old.preview(key))
                && let Some(mut v) = tile.visible(key, camera, view, now, whole)
            {
                v.key.incoming = preview.is_some();
                v.vertical_slot = u16::try_from(index).unwrap_or(u16::MAX);
                out.push(v);
            }
        }
    }
}

impl super::LodTracker {
    /// During the first upload job there may be many residents but none
    /// eligible for a leaf test. A tile leaving alone can draw while unshown.
    pub(in crate::gfx) fn waiting_for_batch<M>(&self, tiles: &Tiles<M>) -> bool {
        self.unshown.len() == tiles.len
            && self.dying.is_empty()
            && tiles.vertical.is_empty()
            && tiles.retained.is_none()
    }
}

impl<M> std::ops::Index<&DrawKey> for Tiles<M> {
    type Output = Tile<M>;

    fn index(&self, key: &DrawKey) -> &Self::Output {
        self.get_drawn(key).expect("resident far tile")
    }
}
