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
    pub(super) history: super::residency::History,
    sorted: Vec<Visible>,
    settled: Option<(DVec3, [glam::Vec4; 6])>,
    coarse: Members<M>,
    fine: FxHashMap<Coord, Cell<M>>,
    /// The bounded set of donor tiles has no overlap with the active
    /// height range. It shares neither cells nor the column fade tracker.
    pub(super) vertical: FxHashMap<DrawKey, Tile<M>>,
    /// Disjoint solid pieces of horizontal tiles. Their lifetime and
    /// publication are tied to the horizontal parent, not the donor bands.
    pub(super) slices: FxHashMap<DrawKey, Tile<M>>,
    pub(super) grid: crate::lod::slices::Grid,
    /// One immutable preceding scene can stand in while this frame is
    /// populating. Its own map never has another retained scene.
    pub(super) retained: Option<Box<super::handoff::Retained<M>>>,
    len: usize,
}

impl<M> Default for Tiles<M> {
    fn default() -> Self {
        Self {
            history: Default::default(),
            sorted: Vec::new(),
            settled: None,
            coarse: Default::default(),
            fine: Default::default(),
            vertical: Default::default(),
            slices: Default::default(),
            grid: Default::default(),
            retained: None,
            len: 0,
        }
    }
}

impl<M> Tiles<M> {
    pub(super) fn invalidate_visible(&mut self) {
        self.settled = None;
    }

    pub(super) fn insert(&mut self, key: TileKey, tile: Tile<M>) {
        self.admit_level(key);
        self.invalidate_visible();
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
        self.invalidate_visible();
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
        self.base_is_empty()
            && self.vertical.is_empty()
            && self.slices.is_empty()
            && self.retained.is_none()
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
        self.invalidate_visible();
        self.lookup_mut(key)
    }

    fn lookup_mut(&mut self, key: &TileKey) -> Option<&mut Tile<M>> {
        match cell(*key) {
            Some(coord) => self.fine.get_mut(&coord)?.tiles.get_mut(key),
            None => self.coarse.get_mut(key),
        }
    }

    pub(in crate::gfx) fn get_drawn(&self, key: &DrawKey) -> Option<&Tile<M>> {
        if let Some((source, _)) = self.previous_draw(*key) {
            return self.retained.as_ref()?.scene.get_drawn(&source);
        }
        self.get_active(key)
    }

    // Upload decisions must use the allocation that owns the record,
    // even while presentation still points at the previous scene.
    pub(super) fn get_active(&self, key: &DrawKey) -> Option<&Tile<M>> {
        if key.dy == 0 {
            self.get(&key.tile)
        } else if key.is_slice() {
            self.slices.get(key)
        } else {
            self.vertical.get(key)
        }
    }

    // Live views only sort water indices here. A hidden shared view may
    // also shrink a tile after invalidating the list for the whole scene.
    pub(super) fn get_drawn_mut(&mut self, key: &DrawKey) -> Option<&mut Tile<M>> {
        if let Some((source, _)) = self.previous_draw(*key) {
            return self.retained.as_mut()?.scene.get_drawn_mut(&source);
        }
        if key.dy == 0 {
            self.lookup_mut(&key.tile)
        } else if key.is_slice() {
            self.slices.get_mut(key)
        } else {
            self.vertical.get_mut(key)
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&TileKey, &Tile<M>)> {
        self.coarse
            .iter()
            .chain(self.fine.values().flat_map(|c| &c.tiles))
    }

    pub(super) fn active_tiles(&self) -> impl Iterator<Item = (DrawKey, &Tile<M>)> {
        self.iter().map(|(&key, tile)| (key.into(), tile)).chain(
            self.vertical
                .iter()
                .chain(&self.slices)
                .map(|(&key, tile)| (key, tile)),
        )
    }

    // Memory censuses and compaction must include both scenes even
    // though at most one is selected by the view and shadow passes.
    pub(in crate::gfx) fn allocated_tiles(&self) -> impl Iterator<Item = (DrawKey, &Tile<M>)> {
        self.active_tiles().chain(
            self.retained
                .iter()
                .flat_map(|old| old.scene.active_tiles()),
        )
    }

    pub(in crate::gfx) fn values(&self) -> impl Iterator<Item = &Tile<M>> {
        self.allocated_tiles().map(|(_, t)| t)
    }

    pub(in crate::gfx) fn values_mut(&mut self) -> impl Iterator<Item = &mut Tile<M>> {
        self.invalidate_visible();
        self.coarse
            .values_mut()
            .chain(self.fine.values_mut().flat_map(|c| c.tiles.values_mut()))
            .chain(self.vertical.values_mut())
            .chain(self.slices.values_mut())
            .chain(self.retained.iter_mut().flat_map(|old| {
                let tiles = &mut old.scene;
                tiles
                    .coarse
                    .values_mut()
                    .chain(tiles.fine.values_mut().flat_map(|c| c.tiles.values_mut()))
                    .chain(tiles.vertical.values_mut())
                    .chain(tiles.slices.values_mut())
            }))
    }

    pub(super) fn into_tiles(mut self) -> impl Iterator<Item = Tile<M>> {
        let retained = self.retained.take();
        self.into_active()
            .chain(retained.into_iter().flat_map(|old| old.scene.into_active()))
            .map(|(_, tile)| tile)
    }

    pub(super) fn into_active(self) -> impl Iterator<Item = (DrawKey, Tile<M>)> {
        debug_assert!(self.retained.is_none());
        self.coarse
            .into_iter()
            .chain(self.fine.into_values().flat_map(|c| c.tiles))
            .map(|(key, tile)| (key.into(), tile))
            .chain(self.vertical)
            .chain(self.slices)
    }

    /// Gives back the capacity a larger far view grew the maps to but the
    /// tiles that left no longer use (`Renderer::release_settled_memory`,
    /// #19332): the tiles that stay keep theirs.
    pub(in crate::gfx) fn shrink_to_fit(&mut self) {
        self.sorted.shrink_to_fit();
        self.coarse.shrink_to_fit();
        self.fine.shrink_to_fit();
        self.vertical.shrink_to_fit();
        self.slices.shrink_to_fit();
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
        self.history.heap_bytes()
            + self.sorted.capacity() * size_of::<Visible>()
            + capacity * (size_of::<TileKey>() + size_of::<Tile<M>>() + 1)
            + self.fine.capacity() * (size_of::<Coord>() + size_of::<Cell<M>>() + 1)
            + (self.vertical.capacity() + self.slices.capacity())
                * (size_of::<DrawKey>() + size_of::<Tile<M>>() + 1)
            + self.retained.as_ref().map_or(0, |old| {
                size_of_val(&**old)
                    + old.scene.heap_bytes()
                    + old.regions.heap_bytes()
                    + old.inherited.capacity() * (size_of::<TileKey>() + 1)
                    + old.confirmed.capacity() * (size_of::<DrawKey>() + 1)
            })
    }

    pub(in crate::gfx) fn visible(
        &self,
        camera: DVec3,
        view: &Frustum,
        now: Instant,
        out: &mut Vec<Visible>,
    ) -> bool {
        if let Some(old) = self.retained.as_ref().filter(|old| old.visible) {
            let (scene, eye) = self.presentation(camera);
            if !old.regions.mixed() {
                return scene.visit_visible(eye, view, now, |v| out.push(v));
            }
            // Cull whole cells in each scene before resolving publication
            // and ownership. A confirmed opaque slab changes key, but its
            // offset from the camera is identical in both coordinate frames.
            self.visit_visible(camera, view, now, |v| {
                if old.regions.showing(v.key.tile) {
                    out.push(v);
                }
            });
            scene.visit_visible(eye, view, now, |mut v| {
                if let Some((key, shift)) = old.destination(v.key) {
                    debug_assert_eq!(key.dy - shift, v.key.dy - old.shift);
                    v.key = key;
                    out.push(v);
                }
            });
            return false;
        }
        self.visit_visible(camera, view, now, |v| out.push(v))
    }

    fn visit_visible(
        &self,
        camera: DVec3,
        view: &Frustum,
        now: Instant,
        mut add: impl FnMut(Visible),
    ) -> bool {
        let mut settled = true;
        let whole = now.checked_sub(super::FADE);
        let fine = self.fine.iter().filter_map(|(&coord, group)| {
            group
                .intersects(coord, camera, view)
                .then_some(&group.tiles)
        });
        for tiles in std::iter::once(&self.coarse).chain(fine) {
            for (&key, tile) in tiles {
                if let Some(v) = tile.visible(key.into(), camera, view, now, whole) {
                    settled &= v.fade == 0;
                    add(v);
                }
            }
        }
        // The cell broad phase assumes y=0. Test each translated mesh at
        // its own origin, even directly above or below full-detail terrain.
        for (&key, tile) in self.vertical.iter().chain(&self.slices) {
            if let Some(v) = tile.visible(key, camera, view, now, whole) {
                settled &= v.fade == 0;
                add(v);
            }
        }
        settled
    }

    /// Take ownership through presentation, as for the shadow and near lists.
    /// Only the CPU frustum candidates are reusable. Occlusion, solid and
    /// translucent draws still use live mesh data and the current frame.
    pub(in crate::gfx) fn take_visible(
        &mut self,
        camera: DVec3,
        view: Option<&Frustum>,
        now: Instant,
        scratch: &mut Vec<Visible>,
    ) -> Vec<Visible> {
        let mut out = std::mem::take(&mut self.sorted);
        let previous = self.settled.take();
        let Some(view) = view else {
            out.clear();
            return out;
        };
        // A mod's warp can change independently of its clip planes.
        let fixed =
            (view.warp.is_none() && self.retained.is_none()).then_some((camera, view.planes));
        if !out.is_empty() && fixed.is_some() && previous == fixed {
            self.settled = fixed;
            return out;
        }
        out.clear();
        let settled = self.visible(camera, view, now, &mut out);
        super::sort_visible(&mut out, scratch);
        if settled {
            self.settled = fixed;
        }
        out
    }

    pub(in crate::gfx) fn restore_visible(&mut self, sorted: Vec<Visible>) {
        self.sorted = sorted;
    }
}

impl Tiles<SectionGpu> {
    pub(in crate::gfx) fn water_mesh(&mut self, key: &DrawKey) -> (i32, &mut SectionGpu) {
        let shift = self.previous_draw(*key).map_or(0, |(_, dy)| dy);
        let tile = self.get_drawn_mut(key).expect("visible resident tile");
        (tile.gpu_y() - shift, tile.drawn_mut())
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
