//! Continue displaying exactly one confirmed far scene through a private
//! vertical handoff. The new quadtree and the new donor map upload in
//! the background, with their own cull slots. No CPU resampling or GPU
//! vertex copies are needed to keep the previous scene on screen.
use super::{
    Bounds, DVec3, DrawKey, FxHashMap, Instant, Renderer, Tile, TileKey, Tiles, Vec3, Visible,
};
use crate::gfx::{SectionGpu, SectionKey, SectionMask, TerrainVertex, resident::WindowEdge};
use crate::mesher::Sides;

// Include both the main mesh and any stand-in, packed or unpacked, in
// the extra vertex allowance. Page slack and external indices are extra.
// The mainland alone can have 550 MiB of already resident far geometry
// before any of the outgoing near sections. Two consecutive strides can
// move another 700 MiB into the same scene. These are retention limits,
// never a reservation or an allocation of another copy of the vertices.
#[derive(Clone, Copy)]
struct Budget {
    bytes: u64,
    tiles: usize,
}

const CONSERVATIVE: Budget = Budget {
    bytes: 256 << 20,
    tiles: 24_576,
};
const DEVICE_LOCAL: Budget = Budget {
    bytes: 1536 << 20,
    tiles: 65_536,
};

fn mesh_bytes(gpu: &SectionGpu) -> u64 {
    let slots = gpu.solid_slots + u64::from(gpu.translucent) * 4;
    slots * size_of::<TerrainVertex>() as u64
}

impl SectionGpu {
    pub(in crate::gfx) fn window_cost(&self) -> (u64, u64) {
        (
            mesh_bytes(self),
            u64::from(self.solid) + u64::from(self.translucent),
        )
    }
}

fn edge_key((x, _, z): SectionKey, y: i32, accumulated: i32, delta: i32) -> DrawKey {
    // y belongs to the frame before the last step. A chain of steps
    // always stores sections relative to the first retained frame.
    DrawKey {
        tile: TileKey { x, z, level: 0 },
        dy: y + accumulated - delta,
        incoming: false,
        section: true,
        carried: false,
    }
}

pub(super) struct Retained<M> {
    pub(super) scene: Tiles<M>,
    first_center: (i32, i32),
    last_center: (i32, i32),
    shift: i32,
    pub(super) transition: Option<Instant>,
    quads: u64,
    bytes: u64,
    tiles: usize,
    budget: Budget,
    // Sections that filled the original distant terrain's holes. Kept
    // separate from the incoming tree's changing set of near columns.
    openings: FxHashMap<(i32, i32), SectionMask>,
    // Original section indices with near geometry, sparse by column.
    edges: FxHashMap<(i32, i32), SectionMask>,
    // A section outside the original height range can come back into
    // the live window on reversal. Only index those now in that window.
    returning: FxHashMap<(i32, i32), SectionMask>,
    // The original vertical tiles followed by sections from the cutout.
    // Only a prefix may be ready. Its order follows scene.vertical exactly.
    draws: Vec<WindowDraw>,
    // Independent of the root tree. Only these supplementary donors roll
    // forward with the camera. Never evict an original tile for one.
    pub(super) previewing: bool,
    // A second shift can arrive before the incoming preview is ready.
    // Check the preceding preview in its own coordinates in that case.
    carried_frame: Option<i32>,
    // A mixed donor can cross the new floor or ceiling. Keep the proof
    // for the previous frame until the adjacent grid replaces it.
    previous_detail: FxHashMap<(i32, i32), SectionMask>,
    // A diagonal can leave one grid behind while still displaying it.
    // Rows of the original scene backed by those older, solid grids.
    backing: FxHashMap<(i32, i32), SectionMask>,
    donors: Vec<DrawKey>,
}

/// The solid pass doesn't need the rest of SectionGpu (including its
/// translucent sort state). Keep the hot fields together for the immutable
/// donors. Facing, depth tests, fade and draw order still use this frame's eye.
pub(in crate::gfx) struct WindowDraw {
    pub sides: Sides,
    pub bounds: [[f32; 3]; 2],
    pub page: u32,
    pub base: u32,
    pub slot: u32,
    pub translucent: bool,
    pub animated: bool,
}

impl WindowDraw {
    fn new(tile: &Tile) -> Self {
        let mesh = &tile.mesh;
        Self {
            sides: mesh.sides,
            bounds: tile
                .cull_bounds(0)
                .expect("vertical tiles have no stand-in"),
            page: mesh.page,
            base: mesh.solid_base(),
            slot: tile.cull_slot,
            translucent: mesh.sorted_indices.is_some(),
            animated: !mesh.animated_layers.is_empty(),
        }
    }
}

impl Retained<SectionGpu> {
    // The incoming tree is still incomplete at the next crossing. Transfer
    // visible donor handles without a readback, vertex copy or fresh upload.
    // Retire superseded handles along with the unused part of that tree.
    fn carry_donors(
        &mut self,
        partial: &mut Tiles,
        delta: i32,
        min_y: i32,
        height: i32,
        now: Instant,
    ) {
        if !self.previewing {
            let (x, z) = self.first_center;
            // Give the previews one stride of lead before the midpoint.
            // On the second 128-block climb the new floor is already at
            // 64, so the water below it needs its donor on this step.
            self.previewing = self.shift.unsigned_abs() + delta.unsigned_abs() >= height as u32 / 2
                || x.abs_diff(self.last_center.0)
                    .max(z.abs_diff(self.last_center.1))
                    >= 8;
            return;
        }

        let frame = self.shift - delta;
        self.carried_frame = Some(frame);
        self.previous_detail.clear();
        let arriving = std::mem::take(&mut partial.vertical);
        let mut donors = std::mem::take(&mut self.donors);
        let mut backing = std::mem::take(&mut self.backing);
        backing.clear();
        self.returning.clear();
        donors.retain(|&key| {
            // A live mesh or confirmed air can replace a returning section
            // between steps, without searching the rolling list per upload.
            let Some(tile) = self.scene.vertical.get(&key) else {
                debug_assert!(key.section);
                return false;
            };
            let covered = receivers(key, tile.bounds, frame, min_y, height).is_some_and(|span| {
                span.covered(|candidate| {
                    self.preview_at(candidate, frame)
                        && arriving.get(&candidate).is_some_and(|t| {
                            t.shown.is_some_and(|s| {
                                now.saturating_duration_since(s) >= 2 * super::FADE
                            })
                        })
                })
            });
            if !covered
                && key.dy.abs_diff(frame) <= (4 * height) as u32
                && distance(key.tile, self.last_center) <= 1536
            {
                if key.section {
                    self.index_returning(key, min_y, height);
                } else if key.dy.unsigned_abs() <= height as u32
                    && (2..=4).contains(&key.tile.level)
                    && tile
                        .shown
                        .is_some_and(|s| now.saturating_duration_since(s) >= 2 * super::FADE)
                {
                    // A tile can have a skirt a block outside its window.
                    // Keep one additional section at each end, and only
                    // cover it with a grid actually spanning that height.
                    let first = (key.dy + 16).max(0) / 16;
                    let end = (height + 16 + key.dy.min(16)) / 16;
                    let rows = SectionMask::below(end as usize).from(first as usize);
                    for cell in cells(key.tile) {
                        *backing.entry(cell).or_default() |= rows;
                    }
                }
                return true;
            }
            let old = self.remove_edge(&key).unwrap();
            self.tiles -= 1;
            self.bytes -= mesh_bytes(&old.mesh);
            self.quads -= u64::from(old.mesh.solid) + u64::from(old.mesh.translucent);
            partial.vertical.insert(key, old);
            false
        });

        self.backing = backing;
        for (draw, tile) in arriving {
            let Some(key) = carried_key(draw, frame).filter(|_| self.preview_at(draw, frame))
            else {
                partial.vertical.insert(draw, tile);
                continue;
            };
            let bytes = mesh_bytes(&tile.mesh);
            if self.tiles >= self.budget.tiles
                || self.bytes + bytes > self.budget.bytes
                || self.scene.vertical.contains_key(&key)
            {
                partial.vertical.insert(draw, tile);
                continue;
            }
            self.tiles += 1;
            self.bytes += bytes;
            self.quads += u64::from(tile.mesh.solid) + u64::from(tile.mesh.translucent);
            self.scene.vertical.insert(key, tile);
            donors.push(key);
        }
        self.donors = donors;
    }

    fn remove_edge(&mut self, key: &DrawKey) -> Option<Tile> {
        let (index, _, tile) = self.scene.vertical.swap_remove_full(key)?;
        if !key.section {
            // The transfer rebuilds this from survivors. Invalidate on
            // individual removals too, including the outermost child.
            self.backing.clear();
        }
        if self.draws.len() > self.scene.vertical.len() {
            self.draws.swap_remove(index);
        } else if index < self.draws.len() {
            // An uncached tail moved into the prepared prefix.
            self.draws[index] = WindowDraw::new(&self.scene.vertical[index]);
        }
        Some(tile)
    }
}

impl Tiles {
    /// A mainland crossing can expose tens of thousands of sections.
    /// Spread preparation over the following frames, never a single burst.
    pub(in crate::gfx) fn prepare_window_draws(&mut self, limit: usize) {
        let Some(old) = &mut self.retained else {
            return;
        };
        let slots = &old.scene.vertical;
        let start = old.draws.len();
        let end = slots.len().min(start.saturating_add(limit));
        if end > start {
            old.draws.reserve(slots.len() - start);
            old.draws
                .extend((start..end).map(|i| WindowDraw::new(&slots[i])));
        }
    }

    /// All solid vertex relocations run before visibility. The index
    /// arena and separate water arena never change a solid base.
    pub(in crate::gfx) fn refresh_window_page(&mut self, page: u32) {
        let Some(old) = &mut self.retained else {
            return;
        };
        for (i, draw) in old.draws.iter_mut().enumerate() {
            if draw.page == page {
                let mesh = &old.scene.vertical[i].mesh;
                draw.page = mesh.page;
                draw.base = mesh.solid_base();
            }
        }
    }

    #[inline]
    pub(in crate::gfx) fn window_draw(&self, v: &Visible) -> Option<&WindowDraw> {
        if v.vertical_slot == u16::MAX || v.key.incoming {
            return None;
        }
        let old = self.retained.as_ref()?;
        let draw = old.draws.get(usize::from(v.vertical_slot))?;
        debug_assert_eq!(draw.slot, self.visible_tile(v).cull_slot);
        Some(draw)
    }
}

// A tile's centre relative to a chunk centre. Work in i64 so that a
// camera near the map edge cannot wrap a distant tile into the near field.
fn distance(tile: TileKey, center: (i32, i32)) -> u64 {
    let axis = |x, c| {
        ((i64::from(x) * 2 + 1) * i64::from(tile.size()) / 2 - (i64::from(c) * 16 + 8))
            .unsigned_abs()
    };
    axis(tile.x, center.0).max(axis(tile.z, center.1))
}

fn carried_key(key: DrawKey, frame: i32) -> Option<DrawKey> {
    Some(DrawKey {
        dy: key.dy.checked_add(frame)?,
        carried: true,
        ..key
    })
}

// The smallest adjacent grid spans four chunks. Both sides of a
// horizontal or vertical boundary must cover the same world cells.
fn cells(tile: TileKey) -> impl Iterator<Item = (i32, i32)> {
    debug_assert!((2..=5).contains(&tile.level));
    let side = 1 << (tile.level - 2);
    let x = tile.x * side;
    let z = tile.z * side;
    (z..z + side).flat_map(move |cz| (x..x + side).map(move |cx| (cx, cz)))
}

// The surface and the caves can be on different grids. A single
// ancestor covers the entire footprint. In the opposite direction all
// the children must be present, including west and north of zero.
fn covered_grid(key: DrawKey, drawn: &mut impl FnMut(DrawKey) -> bool) -> bool {
    let mut ancestor = key;
    while ancestor.tile.level < 4 {
        ancestor.tile = ancestor.tile.parent();
        if drawn(ancestor) {
            return true;
        }
    }
    covered_tile(key, drawn)
}

fn covered_tile(key: DrawKey, drawn: &mut impl FnMut(DrawKey) -> bool) -> bool {
    drawn(key)
        || ((3..=5).contains(&key.tile.level)
            && key
                .tile
                .children()
                .into_iter()
                .all(|tile| covered_tile(DrawKey { tile, ..key }, drawn)))
}

// The only adjacent bands are -2, -1, +1 and +2. A mesh that intersects
// the live volume still needs the real columns. Otherwise it can require
// one adjacent grid or the two on its side of the player.
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
struct Receivers {
    tile: TileKey,
    first: i32,
    last: i32,
}

impl Receivers {
    fn covered(self, mut drawn: impl FnMut(DrawKey) -> bool) -> bool {
        let mut whole =
            |dy| DrawKey::checked(self.tile, dy).is_some_and(|key| covered_grid(key, &mut drawn));
        whole(self.first) && (self.last == self.first || whole(self.last))
    }

    // Start retiring the old mesh only after the last child is solid.
    fn fade(self, now: Instant, since: impl Fn(DrawKey) -> Option<Instant>) -> u32 {
        let mut fade = 64;
        let ready = self.covered(|next| {
            let Some(start) = since(next) else {
                return false;
            };
            let leave = start + super::FADE;
            if now < leave {
                return false;
            }
            fade = fade.min(super::fade_out_code(leave, 0, now) - super::HELD);
            true
        });
        if ready { fade } else { 0 }
    }
}

fn keep_fading(v: &mut Visible, fade: u32) -> bool {
    if fade >= 64 {
        return false;
    }
    if fade > 0 {
        v.old = true;
        let code = super::HELD + u32::from(super::window_level(v.key)) * 129 + fade;
        // A completed tree can already be further through its timed
        // fade. Do not bring those pixels back.
        v.fade = v.fade.max(code);
    }
    true
}

// A boundary can cut through a single island. Require every band
// intersected by the mesh, including both sides of a flat cut face.
fn receivers(
    key: DrawKey,
    bounds: Bounds,
    frame: i32,
    min_y: i32,
    height: i32,
) -> Option<Receivers> {
    let origin = i64::from(key.dy) - i64::from(frame) - i64::from(min_y);
    let lo = origin + bounds.min.y.floor() as i64;
    let hi = origin + bounds.max.y.ceil() as i64;
    let h = i64::from(height);
    let first = (lo - i64::from(lo == hi)).div_euclid(h);
    let last = (hi - i64::from(lo != hi)).div_euclid(h);
    if hi < lo || first < -2 || last > 2 || (first <= 0 && last >= 0) {
        return None;
    }
    Some(Receivers {
        tile: key.tile,
        first: (first * h) as i32,
        last: (last * h) as i32,
    })
}

impl<M> Retained<M> {
    fn index_returning(&mut self, key: DrawKey, min_y: i32, height: i32) {
        let y = i64::from(key.dy) - i64::from(self.shift) - i64::from(min_y);
        if (0..i64::from(height)).contains(&y) {
            self.returning
                .entry((key.tile.x, key.tile.z))
                .or_default()
                .insert(y as usize / 16);
        }
    }

    fn returned_edges(&mut self, column: (i32, i32), supplied: SectionMask) -> SectionMask {
        let Some(held) = self.returning.get_mut(&column) else {
            return SectionMask::EMPTY;
        };
        let replaced = *held & supplied;
        *held = *held & !supplied;
        if held.is_empty() {
            self.returning.remove(&column);
        }
        replaced
    }

    pub(super) fn preview(&self, key: DrawKey) -> bool {
        self.previewing && self.preview_at(key, self.shift)
    }

    fn preview_at(&self, key: DrawKey, frame: i32) -> bool {
        // The trailing band can already contain the sea while the top of
        // the old window is still live. Start drawing it under the center
        // as well, including in a straight climb or dive.
        frame.unsigned_abs() >= 640
            || (frame != 0 && frame.signum() == -key.dy.signum())
            || (i64::from(frame) + i64::from(key.dy)).unsigned_abs() > 1280
            || distance(key.tile, self.first_center) > 512
    }

    pub(super) fn draw_bytes(&self) -> usize {
        self.draws.capacity() * size_of::<WindowDraw>()
            + self.donors.capacity() * size_of::<DrawKey>()
            + (self.returning.capacity()
                + self.previous_detail.capacity()
                + self.backing.capacity())
                * (size_of::<((i32, i32), SectionMask)>() + 1)
    }

    fn open_sections(&self, column: (i32, i32), count: usize) -> SectionMask {
        self.open_sections_at(column, count, self.shift)
    }

    fn still_backed(&self, tile: TileKey, offset: i32, bounds: Bounds, height: i32) -> bool {
        let lo = 16 + offset + bounds.min.y.floor() as i32;
        let hi = 16 + offset + bounds.max.y.ceil() as i32;
        let start = lo - i32::from(lo == hi);
        if start < 0 || hi > height + 32 || hi <= start {
            return false;
        }
        let rows = SectionMask::below((hi as usize).div_ceil(16)).from(start as usize / 16);
        cells(tile).all(|cell| self.backing.get(&cell).is_some_and(|m| *m & rows == rows))
    }

    fn open_sections_at(&self, column: (i32, i32), count: usize, shift: i32) -> SectionMask {
        if shift.unsigned_abs() / 16 >= count as u32 {
            return SectionMask::EMPTY;
        }
        let mut mask = SectionMask::EMPTY;
        if let Some(original) = self.openings.get(&column) {
            if shift == 0 {
                return *original & SectionMask::below(count);
            }
            for index in original.iter() {
                let local = index as i32 - shift / 16;
                if (0..count as i32).contains(&local) {
                    mask.insert(local as usize);
                }
            }
        }
        mask
    }

    fn replaced_edges(
        &mut self,
        column: (i32, i32),
        supplied: SectionMask,
        count: usize,
    ) -> SectionMask {
        if self.shift.unsigned_abs() / 16 >= count as u32 {
            return SectionMask::EMPTY;
        }
        let Some(edges) = self.edges.get_mut(&column) else {
            return SectionMask::default();
        };
        let mut replaced = SectionMask::default();
        for original in edges.iter() {
            let local = original as i32 - self.shift / 16;
            if (0..count as i32).contains(&local) && supplied.contains(local as usize) {
                replaced.insert(original);
            }
        }
        *edges = *edges & !replaced;
        if edges.is_empty() {
            self.edges.remove(&column);
        }
        replaced
    }

    // Detect a horizontal discontinuity between successive observations.
    // A continuous diagonal flight can travel well over eight chunks while
    // the incoming mainland still has gaps. Keep the original world-space
    // tile addresses and update only the last position we saw.
    fn observe(&mut self, center: (i32, i32)) -> bool {
        let (x, z) = self.last_center;
        if x.abs_diff(center.0) > 8 || z.abs_diff(center.1) > 8 {
            return false;
        }
        self.last_center = center;
        true
    }

    // Readiness starts an overlap, never a countdown to show an empty
    // scene. Subsequent refinements of the new tree have their own fades.
    fn replaceable(&mut self, ready: bool, now: Instant) -> bool {
        if ready {
            self.transition.get_or_insert(now);
        }
        self.transition
            .is_some_and(|t| now.saturating_duration_since(t) >= 2 * super::FADE)
    }

    fn follow(&mut self, delta: i32, center: (i32, i32), now: Instant) -> bool {
        // Once the incoming terrain is solid, promote that newer view
        // on the next crossing instead of reverting to an older frame.
        if !self.observe(center)
            || self
                .transition
                .is_some_and(|t| now.saturating_duration_since(t) >= super::FADE)
        {
            return false;
        }
        // The original mainland stays visible from well outside the two
        // adjacent bands. Its storage stays bounded by the original budget.
        // Distance travelled says nothing about the next tree's readiness.
        let Some(shift) = self.shift.checked_add(delta) else {
            return false;
        };
        self.transition = None;
        self.shift = shift;
        true
    }
}

impl<M> Tiles<M> {
    /// An ascending camera can outlive the entire original simulation
    /// volume. With the natural mainland already drawn behind it, move
    /// the handoff with the eye instead of waiting for the last distant
    /// quadtree job. Keep all handles for a reversal. The real columns,
    /// new donors and every mesh within the 64-chunk near halo stay put.
    pub(in crate::gfx) fn backed_mainland(
        &self,
        visible: &mut Vec<Visible>,
        layout: crate::chunk::ColumnLayout,
        eye_y: f64,
        sea: i32,
        now: Instant,
    ) {
        let Some(old) = &self.retained else { return };
        let Some(y) = sea.checked_add(old.shift) else {
            return;
        };
        if !(layout.min_y()..layout.max_y()).contains(&y) {
            return;
        }
        let eye = eye_y + f64::from(old.shift);
        let top = f64::from(layout.max_y());
        // Walk one screen-space rank per 2.5 blocks over 160 blocks.
        // The same rank covers the cutout, water and solids below it.
        let steps = |gap: f64| (((gap - 1024.) * (64. / 160.)) as u32).min(64);
        let ground = steps(eye - top);
        if ground == 0 {
            return;
        }
        visible.retain_mut(|v| {
            let key = v.key;
            if key.incoming || (key.section && key.carried) {
                return true;
            }
            let fade = if key.dy > 0 && !key.section {
                // A carried mesh can hold the ground and several higher
                // islands. The ground is backed, but every part above it
                // still needs a full receiver in the moving view.
                let mut bounds = self.visible_tile(v).drawn_bounds();
                let high = f64::from(key.dy) + f64::from(bounds.max.y);
                let gap = eye - high;
                if high <= top || steps(gap) >= 64 {
                    ground
                } else {
                    // islands.wgsl fades by max(horizontal radius, height).
                    // Use the nearest point of the box, never its center.
                    // Even the nearest possible datum must be at least 240
                    // blocks away, including the 120-block trace interval.
                    let mut backed = steps(gap);
                    if gap >= 240. + 120. {
                        let origin = Vec3::from_array(v.origin);
                        let near = (origin + bounds.min)
                            .max(-(origin + bounds.max))
                            .max(Vec3::ZERO);
                        let radius = (near.x * near.x + near.z * near.z).sqrt();
                        backed = backed.max(steps(f64::from(radius)));
                    }
                    if backed < ground && old.previewing {
                        bounds.min.y = bounds.min.y.max((layout.max_y() - key.dy) as f32);
                        if let Some(span) =
                            receivers(key, bounds, old.shift, layout.min_y(), layout.height())
                        {
                            backed =
                                backed.max(span.fade(now, |next| self.adjacent_since(old, next)));
                        }
                    }
                    backed.min(ground)
                }
            } else {
                ground
            };
            keep_fading(v, fade)
        });
    }

    // A mainland tile can include both a slice through an island and
    // caves below the live view. In that case require the new adjacent
    // band to cover the rest of its footprint too. Donor grid widths
    // are 4, 8 or 16 chunks and align exactly, including west of zero.
    fn adjacent_since(&self, old: &Retained<M>, key: DrawKey) -> Option<Instant> {
        let shown = self.vertical.get(&key)?.shown?;
        Some(if old.preview(key) {
            shown
        } else {
            shown.max(old.transition?)
        })
    }

    /// A donor can move *into* the live volume during a long approach.
    /// Its sampled surface (including the cut at the old window edge)
    /// must not cover the actual blocks. Check the complete footprint of
    /// the drawn mesh, including air, and leave the donor resident so a
    /// reversal can immediately reveal it again.
    pub(in crate::gfx) fn exclude_resolved(
        &self,
        visible: &mut Vec<Visible>,
        detail: &FxHashMap<(i32, i32), SectionMask>,
        layout: crate::chunk::ColumnLayout,
        camera: DVec3,
        radius: i32,
        now: Instant,
    ) {
        let Some(old) = &self.retained else { return };
        let center = crate::gfx::resident::camera_column(camera);
        let height = layout.height();
        let preview =
            old.previewing && old.shift != 0 && old.shift.unsigned_abs() < 3 * height as u32;
        let mut coverage = FxHashMap::default();
        visible.retain_mut(|v| {
            let key = v.key;
            if key.incoming {
                return true;
            }
            // A departing island still has full-resolution block faces.
            // Give those the same depth priority as an ordinary retiring
            // near section while a coarser grid comes in behind them.
            // HELD draws every pixel until the replacement is solid.
            if key.section && key.carried && v.fade == 0 {
                v.fade = super::HELD;
            }
            if (key.section && key.carried)
                || (preview && !key.carried && (key.section || key.dy == 0) && key.tile.level <= 5)
            {
                // A low shore can leave the active slab hundreds of blocks
                // before an island above it. Only test the mesh actually
                // drawn, including the section's offset in the old frame.
                let tile = self.visible_tile(v);
                let footprint = |bounds, frame| {
                    let mut span = receivers(key, bounds, frame, layout.min_y(), height)?;
                    while span.tile.level < 2 {
                        span.tile = span.tile.parent();
                    }
                    Some(span)
                };
                let mut progress = |bounds| {
                    let span = footprint(bounds, old.shift)?;
                    // Only after leaving the live window. A subsequent
                    // stride may no longer sample this part of the world,
                    // even though its actual replacement is still drawn.
                    if !key.carried
                        && !old.backing.is_empty()
                        && old.still_backed(span.tile, key.dy - layout.min_y(), bounds, height)
                    {
                        return Some(64);
                    }
                    // Thousands of held sections share the same few hundred
                    // four-chunk footprints. Share a result only for the
                    // same set of bands, never across the live boundary.
                    let mut fade = *coverage
                        .entry((span, false))
                        .or_insert_with(|| span.fade(now, |next| self.adjacent_since(old, next)));
                    if fade < 64
                        && let Some(frame) = old.carried_frame
                        && let Some(prior) = footprint(bounds, frame)
                    {
                        fade = fade.max(*coverage.entry((prior, true)).or_insert_with(|| {
                            prior.fade(now, |next| {
                                old.scene.vertical.get(&carried_key(next, frame)?)?.shown
                            })
                        }));
                    }
                    Some(fade)
                };
                let whole = progress(tile.drawn_bounds());
                if whole.is_some_and(|fade| !keep_fading(v, fade)) {
                    return false;
                }
                // An island or a cave can still need its own receiver even
                // after leaving the live window. Check the water separately
                // so the opaque part cannot bring back a second ocean.
                if !key.section && tile.drawn_translucent().and_then(progress) == Some(64) {
                    v.translucent = false;
                }
                if whole.is_some() {
                    return true;
                }
            }
            if key.section {
                return true;
            }
            let gap = key.dy.abs_diff(old.shift);
            if key.carried && gap < 3 * height as u32 {
                // A high-resolution mesh can include both the mainland
                // and deep caves. The caves may now be on a coarser grid.
                let tile = self.visible_tile(v);
                let progress = |bounds| {
                    let span = receivers(key, bounds, old.shift, layout.min_y(), height)?;
                    let mut fade = span.fade(now, |next| self.adjacent_since(old, next));
                    if fade < 64
                        && let Some(frame) = old.carried_frame
                        && let Some(prior) = receivers(key, bounds, frame, layout.min_y(), height)
                    {
                        fade = fade.max(prior.fade(now, |next| {
                            // A carried grid is itself part of the previous
                            // scene. Don't let it hide its own layer, even
                            // through a parent or a set of children.
                            let other = carried_key(next, frame)?;
                            (other.dy != key.dy).then_some(())?;
                            old.scene.vertical.get(&other)?.shown
                        }));
                    }
                    Some(fade)
                };
                if progress(tile.drawn_bounds()).is_some_and(|fade| !keep_fading(v, fade)) {
                    return false;
                }
                if tile.drawn_translucent().and_then(progress) == Some(64) {
                    v.translucent = false;
                }
            }
            // On the step that moves the entire donor outside the window
            // it can still be covered by the previous frame's real rim.
            if gap >= height as u32
                && old
                    .carried_frame
                    .is_none_or(|frame| key.dy.abs_diff(frame) >= height as u32)
            {
                return true;
            }
            let [x, _, z] = key.tile.origin();
            let (x, z) = (x >> 4, z >> 4);
            let width = key.tile.size() >> 4;
            let far = |a: i32, c: i32| {
                let b = a + width - 1;
                if a.abs_diff(c) > b.abs_diff(c) { a } else { b }
            };
            if !crate::streaming::in_view_distance(
                center,
                radius,
                far(x, center.0),
                far(z, center.1),
            ) {
                return true;
            }
            let bounds = self.visible_tile(v).drawn_bounds();
            let resolved = |frame: i32, prior: bool| {
                if key.dy.abs_diff(frame) >= height as u32 {
                    return false;
                }
                let offset = key.dy - frame - layout.min_y();
                let lo = offset + bounds.min.y.floor() as i32;
                let hi = offset + bounds.max.y.ceil() as i32;
                if hi <= 0 || lo >= height || hi < lo {
                    return false;
                }
                let whole = |dy| {
                    DrawKey::checked(key.tile, dy).is_some_and(|adjacent| {
                        covered_grid(adjacent, &mut |next| {
                            let since = if prior {
                                carried_key(next, frame)
                                    .and_then(|k| old.scene.vertical.get(&k))
                                    .and_then(|t| t.shown)
                            } else {
                                self.adjacent_since(old, next)
                            };
                            since.is_some_and(|s| now.saturating_duration_since(s) >= super::FADE)
                        })
                    })
                };
                if (lo < 0 && !whole(-height)) || (hi > height && !whole(height)) {
                    return false;
                }
                let first = (lo - i32::from(hi == lo)).max(0) as usize / 16;
                let required =
                    SectionMask::below((hi.min(height) as usize).div_ceil(16)).from(first);
                let columns = if prior { &old.previous_detail } else { detail };
                (z..z + width).all(|cz| {
                    (x..x + width).all(|cx| {
                        columns
                            .get(&(cx, cz))
                            .is_some_and(|mask| *mask & required == required)
                    })
                })
            };
            !resolved(old.shift, false)
                && !old.carried_frame.is_some_and(|frame| resolved(frame, true))
        });
        // Local investigation of changes in coverage during the capped test.
        static CHECK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CHECK.get_or_init(|| std::env::var_os("MX_TRACE_COVER").is_some()) {
            static LAST: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(i32::MIN);
            let y = (camera.y + f64::from(old.shift)).floor() as i32;
            let n = y.div_euclid(4) * 10000 + old.shift;
            if ((1095..1160).contains(&y) || (1350..1422).contains(&y))
                && LAST.swap(n, std::sync::atomic::Ordering::Relaxed) != n
            {
                use std::fmt::Write;
                let mut out = String::with_capacity(4096);
                let mut groups = std::collections::BTreeMap::new();
                for v in visible.iter() {
                    let k = v.key;
                    let kind = if k.incoming {
                        'I'
                    } else if k.section {
                        if k.carried { 'S' } else { 'H' }
                    } else if k.carried {
                        'C'
                    } else if k.dy == 0 {
                        'B'
                    } else {
                        'V'
                    };
                    let off = if k.incoming { old.shift } else { 0 } + k.dy;
                    let id = if k.section {
                        off.div_euclid(128) * 128
                    } else {
                        off
                    };
                    *groups.entry((kind, id)).or_insert(0u32) += 1;
                    if k.section || distance(k.tile, center) > 272 || k.tile.level > 4 {
                        continue;
                    }
                    let tile = self.visible_tile(v);
                    let b = tile.drawn_bounds();
                    let lo = off + b.min.y.floor() as i32;
                    let hi = off + b.max.y.ceil() as i32;
                    if hi < y - 552 || lo >= y {
                        continue;
                    }
                    let [x, _, z] = k.tile.origin();
                    let w = k.tile.size();
                    let cells = |frame: i32, masks: &FxHashMap<(i32, i32), SectionMask>| {
                        let floor = frame + layout.min_y();
                        let first = ((lo - floor).clamp(0, height) / 16) as usize;
                        let high = (((hi - floor).clamp(0, height) + 15) / 16) as usize;
                        let needed = SectionMask::below(high).from(first);
                        let mut missing = 0;
                        let mut gaps = SectionMask::EMPTY;
                        for cz in z / 16..(z + w) / 16 {
                            for cx in x / 16..(x + w) / 16 {
                                let have = masks.get(&(cx, cz)).copied().unwrap_or_default();
                                if have & needed != needed {
                                    missing += 1;
                                    gaps |= needed & !have;
                                }
                            }
                        }
                        let min = gaps.iter().next().map_or(-1, |i| floor + i as i32 * 16);
                        let max = gaps.iter().last().map_or(-1, |i| floor + i as i32 * 16);
                        (missing, min, max)
                    };
                    let current = cells(old.shift, detail);
                    let prior = old
                        .carried_frame
                        .map(|frame| cells(frame, &old.previous_detail));
                    let _ = writeln!(
                        out,
                        "MXtile {n} {kind}{off} {x} {z} {w} {lo} {hi} {} {current:?} {prior:?}",
                        v.fade
                    );
                }
                eprintln!(
                    "MXgroups {n} {y} {} {center:?} {} {groups:?}\n{out}",
                    old.shift,
                    visible.len()
                );
            }
        }
    }

    pub(in crate::gfx) fn keep_previous_detail(
        &mut self,
        detail: &FxHashMap<(i32, i32), SectionMask>,
        retained: &crate::fast_hash::FxHashSet<(i32, i32)>,
    ) {
        let Some(old) = self.retained.as_mut().filter(|r| r.carried_frame.is_some()) else {
            return;
        };
        old.previous_detail.extend(
            detail
                .iter()
                .filter_map(|(k, v)| retained.contains(k).then_some((*k, *v))),
        );
    }

    pub(in crate::gfx) fn forget_previous_mesh(&mut self, (x, y, z): SectionKey) {
        if let Some(old) = &mut self.retained
            && let Some(mask) = old.previous_detail.get_mut(&(x, z))
        {
            mask.remove(y as usize);
        }
    }

    /// The server fills the new end of the window a few packets at a
    /// time. Newly discovered terrain there says nothing about an
    /// already visible island hundreds of blocks away in the same column.
    pub(in crate::gfx) fn uncover_previous_section(&mut self, (x, y, z): SectionKey) {
        if let Some(old) = &self.retained
            && let Some(frame) = old.carried_frame
        {
            let prior = y + (old.shift - frame) / 16;
            if (0..SectionMask::CAPACITY as i32).contains(&prior) {
                self.forget_previous_mesh((x, prior, z));
            }
        }
    }

    pub(in crate::gfx) fn forget_previous_detail(&mut self, columns: &[(i32, i32)]) {
        if let Some(old) = self
            .retained
            .as_mut()
            .filter(|r| !r.previous_detail.is_empty())
        {
            for column in columns {
                old.previous_detail.remove(column);
            }
        }
    }

    /// The original cutout needs its overlapping sections. Later in the
    /// same flight, preserve the exposed rim of each subsequent window
    /// while its own adjacent tiles are still coming in.
    pub(in crate::gfx) fn carries_sections(&self, delta: i32, count: usize) -> bool {
        self.retained.as_ref().is_some_and(|old| {
            old.shift.abs_diff(delta) / 16 < count as u32 || (delta != 0 && old.previewing)
        })
    }

    // A moving island beyond the original window has no primary mesh to
    // fill an opening in the middle. Even a row hidden from the previous
    // eye can be exposed from the opposite side of the cut.
    pub(in crate::gfx) fn carries_islands(&self, delta: i32, count: usize) -> bool {
        self.retained.as_ref().is_some_and(|old| {
            old.previewing && delta != 0 && old.shift.abs_diff(delta) / 16 >= count as u32
        })
    }

    pub(in crate::gfx) fn retained_opening(&self, column: (i32, i32)) -> bool {
        self.retained
            .as_ref()
            .is_some_and(|old| old.openings.contains_key(&column))
    }

    /// The old address is from just before this step. The retained
    /// scene has already advanced by delta.
    pub(in crate::gfx) fn required_edges(
        &self,
        column: (i32, i32),
        count: usize,
        delta: i32,
    ) -> SectionMask {
        self.retained.as_ref().map_or(SectionMask::EMPTY, |old| {
            old.open_sections_at(column, count, old.shift - delta)
        })
    }

    /// The eye in the previous frame is local_y + (new_origin - old_origin).
    /// This changes neither the visible mesh coordinates nor the global eye.
    pub(in crate::gfx) fn presentation(&self, mut camera: DVec3) -> (&Self, DVec3) {
        if let Some(old) = self.retained.as_ref() {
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
        quads: u64,
        bytes: u64,
        budget: Budget,
    ) {
        debug_assert!(self.retained.is_none());
        let scene = std::mem::take(self);
        let tiles = scene.active_len();
        self.retained = Some(Box::new(Retained {
            scene,
            first_center: center,
            last_center: center,
            shift,
            transition: None,
            quads,
            bytes,
            tiles,
            budget,
            openings: FxHashMap::default(),
            edges: FxHashMap::default(),
            returning: FxHashMap::default(),
            draws: Vec::new(),
            previewing: false,
            carried_frame: None,
            previous_detail: FxHashMap::default(),
            backing: FxHashMap::default(),
            donors: Vec::new(),
        }));
    }
}

impl Renderer {
    // Drop the view immediately, but do not walk a whole world's worth
    // of maps, allocation records and vertex ranges on the handoff frame.
    // No retired tile is drawable. Keep at most one batch, even on jumps.
    fn retire_far_scene(&mut self, scene: Tiles) {
        if !scene.is_empty() {
            self.reclaim_lod_tiles(usize::MAX);
            self.lod_reclaim = Some(Box::new(scene.into_tiles()));
        }
    }

    pub(in crate::gfx) fn reclaim_lod_tiles(&mut self, limit: usize) {
        let Some(mut tiles) = self.lod_reclaim.take() else {
            return;
        };
        for _ in 0..limit {
            let Some(tile) = tiles.next() else {
                return;
            };
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
        }
        self.lod_reclaim = Some(tiles);
    }

    pub fn release_lod_handoff(&mut self) {
        if let Some(old) = self.lods.retained.take() {
            self.retire_far_scene(old.scene);
        }
    }

    pub fn lod_handoff(&self) -> Option<(u64, u64)> {
        self.lods
            .retained
            .as_ref()
            .map(|scene| (scene.quads, scene.bytes))
    }

    fn handoff_budget(&self) -> Budget {
        if self.info.device_type == wgpu::DeviceType::DiscreteGpu
            && self.info.backend != wgpu::Backend::Gl
            && !self.arena.using_host_memory()
            && !self
                .translucent_arena
                .as_ref()
                .is_some_and(|a| a.using_host_memory())
        {
            DEVICE_LOCAL
        } else {
            CONSERVATIVE
        }
    }

    fn far_scene_cost(&self, budget: Budget) -> Option<(u64, u64)> {
        let mut bytes = 0u64;
        let mut quads = 0u64;
        if self.lods.active_len() > budget.tiles {
            return None;
        }
        for (_, tile) in self.lods.active_tiles() {
            let mesh = tile.drawn();
            if tile.shown.is_some() {
                quads += u64::from(mesh.solid) + u64::from(mesh.translucent);
            }
            for gpu in std::iter::once(&*tile.mesh).chain(tile.previous.iter().map(|t| &t.mesh)) {
                bytes += mesh_bytes(gpu);
                if bytes > budget.bytes {
                    return None;
                }
            }
        }
        (quads > 0).then_some((quads, bytes))
    }

    /// Grow the dense table before the first crossing. It starts as the
    /// active donor map and moves intact to the retained scene. Leave room
    /// for additional donors so a late upload doesn't trigger another grow.
    pub(in crate::gfx) fn prepare_window_edges(&mut self) {
        if self.lods.retained.is_some() || self.sections.len() < 4096 || self.lods.is_empty() {
            return;
        }
        let limit = self.handoff_budget().tiles;
        let map = &mut self.lods.vertical;
        let target = (self.sections.len() + map.len())
            .min(limit)
            .next_power_of_two()
            .min(limit);
        if map.capacity() < target {
            map.reserve(target - map.len());
        }
    }

    pub(in crate::gfx) fn reserve_window_edges(&mut self, sections: usize, columns: usize) {
        if let Some(old) = &mut self.lods.retained {
            let extra = sections.min(old.budget.tiles.saturating_sub(old.tiles));
            old.scene.vertical.reserve(extra);
            old.edges.reserve(columns.min(extra));
        }
    }

    // Keep track of the cutout which is actually on screen, including its
    // full direction-independent reachability before a horizontal move can
    // put the trailing edge outside the current graph.
    fn remember_openings(&mut self) {
        let Some(old) = self.lods.retained.as_mut() else {
            return;
        };
        let count = self.layout.sections();
        let all = SectionMask::below(count);
        old.openings.reserve(self.lod_cutout.len());
        for &column in &self.lod_cutout {
            let visible = if self.window_culling {
                self.occlusion.visible_column(column, count, all)
            } else {
                all
            };
            old.openings.insert(column, visible);
        }
    }

    /// A diagonal flight can unload the trailing columns while the
    /// original scene still needs them. Move just their exposed sections
    /// to the same store as those leaving through an end of the window.
    pub(in crate::gfx) fn hold_departing_column(&mut self, column: (i32, i32)) {
        let Some(old) = self.lods.retained.as_ref() else {
            return;
        };
        let wanted = old.open_sections(column, self.layout.sections());
        if wanted.is_empty()
            || crate::mesher::has_section_geometry()
            || crate::mesher::has_custom_block_tint_sources()
            || self.capture_copies.is_some()
        {
            return;
        }
        let now = Instant::now();
        let mut released = std::mem::take(&mut self.window_reclaim);
        for y in wanted.iter() {
            let key = (column.0, y as i32, column.1);
            if self.block_entities.contains_key(&key) {
                continue;
            }
            let Some((mut mesh, bounds)) = self.sections.detach(key) else {
                continue;
            };
            if let Some(gpu) = &mut self.gpu_culling
                && let Some(id) = mesh.gpu_id.take()
            {
                gpu.records.remove(id);
            }
            let edge = WindowEdge { bounds, cost: None };
            self.hold_window_edge(key, 0, mesh, edge, now, &mut released);
        }
        self.window_reclaim = released;
    }

    /// The outgoing primary tiles have holes for full-detail columns.
    /// Keep their exposed end sections in the *same* GPU coordinate frame
    /// until the new translated band can cover them. No vertex copy or
    /// appearance in the new window's collision or occlusion data.
    pub(in crate::gfx) fn hold_window_edge(
        &mut self,
        section: SectionKey,
        delta: i32,
        mesh: Box<SectionGpu>,
        edge: WindowEdge,
        now: Instant,
        released: &mut Vec<Box<SectionGpu>>,
    ) -> bool {
        if !self.lods.carries_sections(delta, self.layout.sections()) {
            released.push(mesh);
            return false;
        }
        let old = self.lods.retained.as_ref().unwrap();
        let y = self.layout.section_y(section.1 as usize);
        let Some(height) = (old.shift - delta).checked_add(y) else {
            released.push(mesh);
            return false;
        };
        let mut key = edge_key(section, height, 0, 0);
        let index = self.layout.section_index(key.dy);
        if index.is_none() && (!old.previewing || delta == 0) {
            released.push(mesh);
            return false;
        }
        key.carried = index.is_none();
        let (bytes, quads) = edge.cost.unwrap_or_else(|| mesh.window_cost());
        if old.tiles >= old.budget.tiles || old.bytes + bytes > old.budget.bytes {
            released.push(mesh);
            return false;
        }
        let slot = self.allocate_lod_cull_slot();
        let old = self.lods.retained.as_mut().unwrap();
        let indexmap::map::Entry::Vacant(entry) = old.scene.vertical.entry(key) else {
            self.lod_cull_free.push(slot);
            released.push(mesh);
            return true;
        };
        old.bytes += bytes;
        old.quads += quads;
        old.tiles += 1;
        let [min, max] = edge.bounds.unwrap_or([Vec3::ZERO, Vec3::splat(16.)]);
        entry.insert(Tile::vertical_resident(
            mesh,
            Bounds { min, max },
            slot,
            now,
        ));
        if let Some(index) = index {
            old.edges
                .entry((section.0, section.2))
                .or_default()
                .insert(index);
        } else {
            old.donors.push(key);
            old.index_returning(key, self.layout.min_y(), self.layout.height());
        }
        true
    }

    /// On a reversal, a held edge can come back into the near window.
    /// Drop precisely the geometry replaced by an upload or confirmed air.
    pub(in crate::gfx) fn replace_window_edges(
        &mut self,
        (x, z): (i32, i32),
        supplied: SectionMask,
    ) {
        let Some(old) = self.lods.retained.as_mut() else {
            return;
        };
        let replaced = old.replaced_edges((x, z), supplied, self.layout.sections());
        let returning = old.returned_edges((x, z), supplied);
        let shift = old.shift;
        let original = replaced.iter().map(|index| (index, 0, false));
        let live = returning.iter().map(|index| (index, shift, true));
        for (index, offset, carried) in original.chain(live) {
            let mut key = edge_key(
                (x, index as i32, z),
                self.layout.section_y(index),
                offset,
                0,
            );
            key.carried = carried;
            let old = self.lods.retained.as_mut().unwrap();
            let Some(tile) = old.remove_edge(&key) else {
                continue;
            };
            old.tiles -= 1;
            old.bytes -= mesh_bytes(&tile.mesh);
            old.quads -= u64::from(tile.mesh.solid) + u64::from(tile.mesh.translucent);
            self.lod_cull_free.push(tile.cull_slot);
            self.release_tile(tile);
        }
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
        self.islands.shift(delta);
        if let Some(mut previous) = self.lods.retained.take() {
            if previous.follow(delta, center, now) {
                let mut partial = std::mem::take(&mut self.lods);
                previous.carry_donors(
                    &mut partial,
                    delta,
                    self.layout.min_y(),
                    self.layout.sections() as i32 * 16,
                    now,
                );
                self.retire_far_scene(partial);
                self.lods.retained = Some(previous);
                self.reset_lod_batches();
                return;
            }
            self.retire_far_scene(previous.scene);
        }
        let budget = self.handoff_budget();
        let Some((quads, bytes)) = self.far_scene_cost(budget) else {
            self.clear_lod_meshes();
            return;
        };
        self.lods.retain_scene(delta, center, quads, bytes, budget);
        self.remember_openings();
        self.reset_lod_batches();
    }

    /// Switch both terrain groups together. The spatial extent and memory
    /// allowance stay bounded even if loading the new view is slow.
    pub fn present_lods(&mut self, camera: [f64; 3], ready: bool) {
        let Some(old) = &mut self.lods.retained else {
            return;
        };
        let now = Instant::now();
        let center = (
            (camera[0].floor() as i32) >> 4,
            (camera[2].floor() as i32) >> 4,
        );
        if !old.observe(center)
            || old.replaceable(ready && self.lod_pending.is_none(), now)
            || self.capture_copies.is_some()
        {
            self.release_lod_handoff();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Duration, FADE, Frustum};
    use super::*;

    fn tile(id: u32, now: Instant) -> Tile<u32> {
        Tile {
            mesh: Box::new(id),
            translucent_y: None,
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
    fn maxless_covered_mainland_follows_the_eye_and_reappears_on_descent() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let mut lods = Tiles::default();
        let above = DrawKey::checked(KEY, 640).unwrap();
        let below = DrawKey::checked(KEY, -640).unwrap();
        lods.insert(KEY, tile(1, now));
        lods.vertical
            .insert(edge_key((0, 0, 0), 64, 128, 128), tile(2, now));
        lods.vertical.insert(below, tile(3, now));
        lods.vertical.insert(above, tile(4, now));
        lods.retain_scene(1408, (0, 0), 4, 128, CONSERVATIVE);
        lods.retained.as_mut().unwrap().previewing = true;
        lods.vertical.insert(above, tile(5, now));
        let draw = |height, sea| {
            let mut visible = vec![];
            let camera = DVec3::Y * (height - 1408.);
            lods.visible(camera, &view, now, &mut visible);
            lods.backed_mainland(&mut visible, layout, camera.y, sea - 1408, now);
            let mut ranks: Vec<_> = visible
                .iter()
                .map(|v| {
                    (
                        lods.visible_tile(v).cull_slot,
                        v.fade.saturating_sub(1) % 129,
                    )
                })
                .collect();
            ranks.sort_unstable();
            ranks
        };
        let complete = [(1, 0), (2, 0), (3, 0), (4, 0), (5, 0)];
        assert_eq!(draw(1472., 62), complete);
        assert_eq!(draw(1552., 62), [(1, 96), (2, 96), (3, 96), (4, 0), (5, 0)]);
        assert_eq!(draw(1644., 62), [(4, 0), (5, 0)]);
        assert_eq!(draw(1644., -2048), complete);
        assert_eq!(draw(1456., 62), complete);
    }

    #[test]
    fn maxless_diagonal_tail_yields_to_radius_or_both_receivers_and_returns_when_reversing() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let mut lods = Tiles::default();
        let tile_key = TileKey {
            x: 10,
            z: 0,
            level: 2,
        };
        // An older four-block mesh spans 192..832 and crosses the new
        // boundary at 704. Its upper part now has an eight-block receiver.
        let key = carried_key(DrawKey::checked(tile_key, -640).unwrap(), 1024).unwrap();
        let mut donor = tile(1, now);
        donor.bounds = Bounds {
            min: Vec3::new(0., -192., 0.),
            max: Vec3::new(64., 448., 64.),
        };
        lods.vertical.insert(key, donor);
        lods.retain_scene(1536, (0, 0), 1, 128, CONSERVATIVE);
        lods.retained.as_mut().unwrap().previewing = true;
        let drawn = |lods: &Tiles<u32>, x, z, at| {
            let camera = DVec3::new(x, 1654. - 1536., z);
            let mut visible = vec![];
            lods.visible(camera, &view, at, &mut visible);
            lods.backed_mainland(&mut visible, layout, camera.y, 62 - 1536, at);
            visible.iter().find(|v| v.key == key).map(|v| v.fade)
        };
        // Nearest corner, not the center. Individual axes still lie
        // inside the radius on the last diagonal.
        assert_eq!(drawn(&lods, -354., 0., now), Some(0));
        assert!(drawn(&lods, -464., 0., now).unwrap() > 0);
        assert_eq!(drawn(&lods, -220., -860., now), None);
        assert_eq!(drawn(&lods, 640., 0., now), Some(0));
        let lower = DrawKey::checked(tile_key, -1280).unwrap();
        let upper = DrawKey::checked(tile_key.parent(), -640).unwrap();
        lods.vertical.insert(lower, tile(2, now));
        assert_eq!(drawn(&lods, 640., 0., now + FADE), Some(0));
        // The default fixture is already solid. Preview uploads start
        // fading in at their actual arrival, like try_upload_vertical_lod.
        let mut incoming = tile(3, now);
        incoming.shown = Some(now + FADE);
        lods.vertical.insert(upper, incoming);
        assert_eq!(drawn(&lods, 640., 0., now + FADE), Some(0));
        assert_eq!(drawn(&lods, 640., 0., now + FADE + FADE / 2), Some(0));
        assert!(drawn(&lods, 640., 0., now + 2 * FADE).unwrap() > 0);
        assert_eq!(drawn(&lods, 640., 0., now + 3 * FADE), None);
        lods.vertical.swap_remove(&lower);
        assert_eq!(drawn(&lods, 640., 0., now + 3 * FADE), Some(0));
    }

    #[test]
    fn maxless_mainland_and_water_do_not_reappear_on_the_next_shift() {
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let now = Instant::now();
        let at = now + FADE;
        let whole = TileKey { level: 3, ..KEY };
        let bounds = Bounds {
            min: Vec3::ZERO,
            max: Vec3::splat(16.),
        };
        let wet = |slot| Tile::vertical(crate::gfx::tests::section(2, 1, None), bounds, slot, now);
        for direction in [-1, 1] {
            let mut lods = Tiles::default();
            lods.insert(whole, wet(1));
            let edge = edge_key((4, 16, 4), 64, 128, 128);
            lods.vertical.insert(edge, wet(2));
            let frame = direction * 640;
            lods.retain_scene(frame, (0, 0), 6, 128, CONSERVATIVE);
            lods.retained.as_mut().unwrap().previewing = true;
            let originals = |lods: &Tiles, time| {
                let mut drawn = vec![];
                lods.visible(DVec3::ZERO, &view, time, &mut drawn);
                lods.exclude_resolved(
                    &mut drawn,
                    &FxHashMap::default(),
                    layout,
                    DVec3::ZERO,
                    32,
                    time,
                );
                assert!(drawn.iter().any(|v| v.key.incoming || v.key.carried));
                drawn
                    .iter()
                    .filter(|v| !v.key.incoming && !v.key.carried)
                    .count()
            };
            for (i, child) in whole.children().into_iter().enumerate() {
                let next = DrawKey::checked(child, -frame).unwrap();
                lods.vertical.insert(next, wet(3 + i as u32));
                if i < 3 {
                    assert_eq!(originals(&lods, at), 2);
                }
            }
            assert_eq!(originals(&lods, at), 0);
            let delta = 128 * direction;
            let mut old = lods.retained.take().unwrap();
            assert!(old.follow(delta, (0, 0), at));
            let mut partial = std::mem::take(&mut lods);
            old.carry_donors(&mut partial, delta, layout.min_y(), layout.height(), at);
            assert!(partial.is_empty());
            lods.retained = Some(old);
            assert_eq!(originals(&lods, at), 0);
            // Cross another two steps diagonally. No newly arrived
            // tile covers this patch, but all four children are still
            // drawn at their original world heights.
            for i in 1..=2 {
                let mut old = lods.retained.take().unwrap();
                assert!(old.follow(delta, (-8 * i, 8 * i), at));
                old.carry_donors(
                    &mut Tiles::default(),
                    delta,
                    layout.min_y(),
                    layout.height(),
                    at,
                );
                lods.retained = Some(old);
                assert_eq!(originals(&lods, at), 0);
            }
            let last = DrawKey::checked(whole.children()[3], -frame).unwrap();
            lods.retained
                .as_mut()
                .unwrap()
                .remove_edge(&carried_key(last, frame).unwrap())
                .unwrap();
            assert_eq!(originals(&lods, at), 2);
        }
    }

    #[test]
    fn maxless_shore_yields_before_the_original_island_leaves_the_live_window() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-2000.), Vec3::splat(2000.));
        let piece = TileKey { level: 2, ..KEY };
        let mut lods = Tiles::default();
        // Three upward shifts put the live floor at 192. The water is
        // entirely below it. Part of the island in the same column is not.
        let mut shore = tile(1, now);
        shore.bounds.min.y = -192.;
        shore.bounds.max.y = 73.;
        lods.insert(piece, shore);
        lods.vertical
            .insert(edge_key((0, 15, 0), 48, 128, 128), tile(2, now));
        lods.vertical
            .insert(edge_key((0, 24, 0), 192, 128, 128), tile(3, now));
        let mut cut = tile(4, now);
        cut.bounds.min.y = 157.;
        cut.bounds.max.y = 205.;
        lods.insert(piece.children()[3], cut);
        lods.retain_scene(384, (0, 0), 4, 128, CONSERVATIVE);
        lods.retained.as_mut().unwrap().previewing = true;
        let inspect = |lods: &Tiles<u32>, at| {
            let mut visible = Vec::new();
            lods.visible(DVec3::ZERO, &view, at, &mut visible);
            lods.exclude_resolved(
                &mut visible,
                &FxHashMap::default(),
                layout,
                DVec3::ZERO,
                32,
                at,
            );
            let mut slots = visible
                .iter()
                .map(|v| lods.visible_tile(v).cull_slot)
                .collect::<Vec<_>>();
            slots.sort_unstable();
            slots
        };
        assert_eq!(inspect(&lods, now), [1, 2, 3, 4]);
        let mut incoming = tile(5, now);
        incoming.shown = Some(now);
        lods.vertical
            .insert(DrawKey::checked(piece, -640).unwrap(), incoming);
        assert_eq!(inspect(&lods, now + FADE), [1, 2, 3, 4, 5]);
        assert_eq!(inspect(&lods, now + 2 * FADE), [3, 4, 5]);
        // The same mesh must return if the replacement is evicted.
        lods.vertical.clear();
        assert_eq!(inspect(&lods, now + 2 * FADE), [1, 2, 3, 4]);
    }

    #[test]
    fn maxless_water_in_a_mixed_tile_waits_for_every_child_and_returns_on_reversal() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-2000.), Vec3::splat(2000.));
        let parent = TileKey {
            level: 3,
            x: -1,
            z: 1,
        };
        let mut lods = Tiles::default();
        let wet = |slot| {
            Tile::vertical(
                crate::gfx::tests::section(1, 1, None),
                Bounds {
                    min: Vec3::ZERO,
                    max: Vec3::new(128., 300., 128.),
                },
                slot,
                now,
            )
        };
        let mut shore = wet(1);
        // Only the stand-in actually on screen has its water below the cut.
        shore.translucent_y = Some([62., 270.]);
        shore.previous = Some(Box::new(super::super::StandIn {
            mesh: crate::gfx::tests::section(2, 1, None),
            bounds: shore.bounds,
            translucent_y: Some([62., 63.]),
            since: None,
        }));
        lods.insert(parent, shore);
        lods.retain_scene(128, (0, 0), 1, 128, CONSERVATIVE);
        let old = lods.retained.as_mut().unwrap();
        assert!(old.follow(128, (0, 0), now));
        old.carry_donors(
            &mut Tiles::default(),
            128,
            layout.min_y(),
            layout.height(),
            now,
        );
        let water = |lods: &Tiles, at| {
            let mut visible = Vec::new();
            lods.visible(DVec3::ZERO, &view, at, &mut visible);
            lods.exclude_resolved(
                &mut visible,
                &FxHashMap::default(),
                layout,
                DVec3::ZERO,
                32,
                at,
            );
            // The opaque island remains visible throughout.
            visible
                .iter()
                .find(|v| v.key == parent.into())
                .unwrap()
                .translucent
        };
        let end = now + 2 * FADE;
        for key in parent.children() {
            assert!(water(&lods, end));
            let mut piece = wet(3);
            piece.shown = Some(now);
            lods.vertical
                .insert(DrawKey::checked(key, -640).unwrap(), piece);
        }
        assert!(water(&lods, now + FADE));
        assert!(!water(&lods, end));
        let old = lods.retained.as_mut().unwrap();
        old.shift = 128;
        assert!(water(&lods, end));
        let old = lods.retained.as_mut().unwrap();
        old.shift = 256;
        old.scene.get_mut(&parent).unwrap().previous = None;
        assert!(water(&lods, end));
    }

    #[test]
    fn maxless_water_stays_single_under_a_mixed_island_when_grids_roll() {
        let start = Instant::now();
        let now = start + 2 * FADE;
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-2000.), Vec3::splat(2000.));
        let patch = TileKey {
            x: -2,
            z: 1,
            level: 2,
        };
        // Water at 62..63 and an island at 360 need two different
        // receivers at the old floor of 704. Only the lower one exists.
        let mixed = carried_key(DrawKey::checked(patch, -640).unwrap(), 768).unwrap();
        let lower = DrawKey::checked(patch, -1280).unwrap();
        let wet = |slot, bottom, top| {
            Tile::vertical(
                crate::gfx::tests::section(1, 1, None),
                Bounds {
                    min: Vec3::new(0., bottom, 0.),
                    max: Vec3::new(64., top, 64.),
                },
                slot,
                start,
            )
        };
        let mut shore = wet(1, -66., 232.);
        shore.translucent_y = Some([-66., -65.]);
        let mut ocean = wet(2, 446., 447.);
        ocean.translucent_y = Some([446., 447.]);
        let mut lods = Tiles::default();
        lods.vertical.insert(mixed, shore);
        lods.retain_scene(896, (0, 0), 1, 128, CONSERVATIVE);
        lods.retained.as_mut().unwrap().previewing = true;
        let check = |lods: &Tiles, water| {
            let mut visible = Vec::new();
            lods.visible(DVec3::ZERO, &view, now, &mut visible);
            lods.exclude_resolved(
                &mut visible,
                &FxHashMap::default(),
                layout,
                DVec3::ZERO,
                32,
                now,
            );
            assert!(visible.iter().any(|v| v.key == mixed));
            assert_eq!(
                visible
                    .into_iter()
                    .filter(|v| v.translucent)
                    .map(|v| v.key)
                    .collect::<Vec<_>>(),
                vec![water]
            );
        };
        check(&lods, mixed);
        lods.vertical.insert(lower, ocean);
        check(
            &lods,
            DrawKey {
                incoming: true,
                ..lower
            },
        );
        let mut old = lods.retained.take().unwrap();
        assert!(old.follow(128, (-8, 8), now));
        old.carry_donors(&mut lods, 128, layout.min_y(), layout.height(), now);
        lods.retained = Some(old);
        let held = carried_key(lower, 896).unwrap();
        check(&lods, held);
        lods.retained.as_mut().unwrap().remove_edge(&held).unwrap();
        check(&lods, mixed);
    }

    #[test]
    fn maxless_island_above_the_original_window_waits_for_its_grid_and_can_return() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let mut lods = Tiles::<u32>::default();
        let mut rim = edge_key((-1, 2, 0), 736, 0, 0);
        rim.carried = true;
        lods.vertical.insert(rim, tile(1, now));
        lods.retain_scene(1024, (0, 0), 1, 128, CONSERVATIVE);
        lods.retained.as_mut().unwrap().previewing = true;
        assert!(lods.carries_sections(128, 40));
        assert!(lods.carries_islands(128, 40));
        assert!(!lods.carries_islands(0, 40));
        let shown = |lods: &Tiles<u32>, at| {
            let mut draws = vec![];
            lods.visible(DVec3::ZERO, &view, at, &mut draws);
            lods.exclude_resolved(
                &mut draws,
                &FxHashMap::default(),
                layout,
                DVec3::ZERO,
                32,
                at,
            );
            draws.into_iter().find(|v| v.key == rim).map(|v| v.fade)
        };
        assert_eq!(shown(&lods, now), Some(super::super::HELD));
        let grid = DrawKey::checked(
            TileKey {
                x: -1,
                level: 2,
                ..KEY
            },
            -640,
        )
        .unwrap();
        let mut below = tile(2, now);
        below.shown = Some(now);
        lods.vertical.insert(grid, below);
        assert!(shown(&lods, now + FADE).is_some_and(|f| f > super::super::HELD));
        assert_eq!(shown(&lods, now + 2 * FADE), None);
        let old = lods.retained.as_mut().unwrap();
        assert!(old.follow(-128, (0, 0), now));
        old.index_returning(rim, -192, 640);
        assert!(
            old.returned_edges((-1, 0), SectionMask::single(3))
                .is_empty()
        );
        assert_eq!(
            old.returned_edges((-1, 0), SectionMask::below(40)),
            SectionMask::single(2)
        );
        assert!(old.returning.is_empty());
    }

    #[test]
    fn maxless_mixed_donor_cannot_cover_a_complete_previous_island_during_a_shift() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let mut lods = Tiles::default();
        let grid = TileKey {
            x: -1,
            level: 2,
            ..KEY
        };
        // A single mesh spans Y 832..1280. The old floor was 960 and
        // the new floor is 1088. Keep the snow above the cut sharp while
        // we wait for the new lower grid.
        let donor = carried_key(DrawKey::checked(grid, 640).unwrap(), 384).unwrap();
        let mut mixed = tile(1, now);
        mixed.bounds.min.y = -192.;
        mixed.bounds.max.y = 256.;
        lods.vertical.insert(donor, mixed);
        let lower = carried_key(DrawKey::checked(grid, -640).unwrap(), 1152).unwrap();
        lods.vertical.insert(lower, tile(2, now));
        lods.retain_scene(1280, (0, 0), 2, 128, CONSERVATIVE);
        let old = lods.retained.as_mut().unwrap();
        old.previewing = true;
        old.carried_frame = Some(1152);
        let drawn = |lods: &Tiles<u32>| {
            let mut draws = vec![];
            lods.visible(DVec3::ZERO, &view, now, &mut draws);
            lods.exclude_resolved(
                &mut draws,
                &FxHashMap::default(),
                layout,
                DVec3::ZERO,
                32,
                now,
            );
            draws.iter().any(|v| v.key == donor)
        };
        assert!(drawn(&lods));
        let all: FxHashMap<_, _> = (-4..0)
            .flat_map(|x| (0..4).map(move |z| ((x, z), SectionMask::below(20))))
            .collect();
        let retained = all.keys().copied().collect();
        lods.keep_previous_detail(&all, &retained);
        assert!(!drawn(&lods));
        // The new roof and row 12 (old row 20) are above the mixed
        // donor. Row 11, originally row 19, intersects its top.
        lods.uncover_previous_section((-3, 39, 1));
        lods.uncover_previous_section((-3, 12, 1));
        assert!(!drawn(&lods));
        lods.uncover_previous_section((-3, 11, 1));
        assert!(drawn(&lods));
        lods.keep_previous_detail(&all, &retained);
        lods.forget_previous_mesh((-3, 2, 1));
        assert!(drawn(&lods));
        lods.keep_previous_detail(&all, &retained);
        lods.forget_previous_detail(&[(-3, 1)]);
        assert!(drawn(&lods));
        lods.keep_previous_detail(&all, &retained);
        lods.retained
            .as_mut()
            .unwrap()
            .scene
            .vertical
            .swap_remove(&lower);
        assert!(drawn(&lods));
    }

    #[test]
    fn maxless_island_at_the_cut_stays_visible_without_a_coarse_cap_in_both_directions() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        for direction in [-1, 1] {
            let mut lods = Tiles::default();
            let mut island = tile(1, now);
            // This last slice of the old donor sits entirely inside the
            // outgoing 128 blocks, beyond the new roof or under the floor.
            let (base, row) = if direction > 0 {
                (384., 4)
            } else {
                (-128., 36)
            };
            island.bounds.min.y = base;
            island.bounds.max.y = base + 16.;
            let donor = carried_key(
                DrawKey::checked(KEY, -640 * direction).unwrap(),
                1024 * direction,
            )
            .unwrap();
            lods.vertical.insert(donor, island);
            lods.retain_scene(1024 * direction, (0, 0), 1, 128, CONSERVATIVE);
            let old = lods.retained.as_mut().unwrap();
            old.previewing = true;
            old.carried_frame = Some(896 * direction);
            old.previous_detail.insert((0, 0), SectionMask::single(row));
            let shown = |lods: &Tiles<u32>| {
                let mut draws = vec![];
                lods.visible(DVec3::ZERO, &view, now, &mut draws);
                lods.exclude_resolved(
                    &mut draws,
                    &FxHashMap::default(),
                    layout,
                    DVec3::ZERO,
                    32,
                    now,
                );
                draws.iter().any(|v| v.key == donor)
            };
            assert!(!shown(&lods));
            lods.forget_previous_mesh((0, row as i32, 0));
            assert!(shown(&lods));
        }
    }

    #[test]
    fn maxless_donor_yields_only_to_the_complete_drawn_footprint_and_returns_on_reversal() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let mut lods = Tiles::default();
        let donor = DrawKey::checked(
            TileKey {
                x: -1,
                level: 1,
                ..KEY
            },
            -640,
        )
        .unwrap();
        let mut surface = tile(1, now);
        surface.bounds.max.y = 17.;
        lods.vertical.insert(donor, surface);
        lods.retain_scene(-512, (0, 0), 1, 128, CONSERVATIVE);
        // Y -128 to -111 touches rows 4 and 5 of the incoming view.
        let mut detail = FxHashMap::default();
        for x in -2..0 {
            for z in 0..2 {
                detail.insert((x, z), SectionMask::below(6).from(4));
            }
        }
        let count = |lods: &Tiles<u32>, detail: &_, radius| {
            let mut draws = vec![];
            lods.visible(DVec3::ZERO, &view, now, &mut draws);
            lods.exclude_resolved(&mut draws, detail, layout, DVec3::ZERO, radius, now);
            draws.len()
        };
        assert_eq!(count(&lods, &detail, 1), 1);
        assert_eq!(count(&lods, &detail, 32), 0);
        detail.get_mut(&(-1, 1)).unwrap().remove(5);
        assert_eq!(count(&lods, &detail, 32), 1);
        detail.get_mut(&(-1, 1)).unwrap().insert(5);
        assert_eq!(count(&lods, &detail, 32), 0);
        assert!(lods.retained.as_mut().unwrap().follow(128, (0, 0), now));
        assert_eq!(count(&lods, &detail, 32), 1);
    }

    #[test]
    fn maxless_cut_island_also_waits_for_the_caves_below_the_live_volume() {
        let now = Instant::now();
        let layout = crate::chunk::ColumnLayout::new(-192, 640).unwrap();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let mut lods = Tiles::default();
        let footprint = TileKey {
            x: -1,
            level: 2,
            ..KEY
        };
        let donor = DrawKey::checked(footprint, -640).unwrap();
        let mut surface = tile(1, now);
        surface.bounds.min.y = -192.;
        surface.bounds.max.y = 448.;
        lods.vertical.insert(donor, surface);
        lods.retain_scene(-256, (90, 0), 1, 128, CONSERVATIVE);
        lods.retained.as_mut().unwrap().previewing = true;
        let mut detail = FxHashMap::default();
        for x in -4..0 {
            for z in 0..4 {
                detail.insert((x, z), SectionMask::below(16));
            }
        }
        let held = |lods: &Tiles<u32>, at| {
            let mut draws = vec![];
            lods.visible(DVec3::ZERO, &view, at, &mut draws);
            lods.exclude_resolved(&mut draws, &detail, layout, DVec3::ZERO, 32, at);
            draws.into_iter().any(|v| !v.key.incoming)
        };
        assert!(held(&lods, now));
        let below = DrawKey::checked(footprint.parent(), -640).unwrap();
        let mut caves = tile(2, now);
        caves.shown = Some(now);
        lods.vertical.insert(below, caves);
        assert!(held(&lods, now));
        assert!(!held(&lods, now + FADE));
        lods.vertical.clear();
        assert!(held(&lods, now + FADE));
    }

    #[test]
    fn maxless_moving_donors_stay_visible_across_zero_and_wait_for_whole_replacements() {
        let now = Instant::now();
        let view = Frustum::boxed(Vec3::splat(-4000.), Vec3::splat(4000.));
        let far = TileKey {
            x: 10,
            level: 2,
            ..KEY
        };
        let donor = DrawKey::checked(far, -640).unwrap();
        let bounds = Bounds {
            min: Vec3::ZERO,
            max: Vec3::splat(16.),
        };
        let gpu =
            |slot, at| Tile::vertical(crate::gfx::tests::section(2, 0, None), bounds, slot, at);
        let mut lods = Tiles::default();
        lods.insert(far, gpu(1, now));
        lods.retain_scene(640, (0, 0), 2, 128, CONSERVATIVE);
        lods.retained.as_mut().unwrap().previewing = true;
        lods.vertical.insert(donor, gpu(2, now));
        let inspect = |lods: &Tiles, y: f64, at| {
            let mut visible = vec![];
            lods.visible(DVec3::new(640., y, 0.), &view, at, &mut visible);
            let mut result = visible
                .iter()
                .map(|v| {
                    let tile = lods.visible_tile(v);
                    assert_eq!(lods[&v.key].cull_slot, tile.cull_slot);
                    (tile.cull_slot, v.origin, v.distance, v.fade)
                })
                .collect::<Vec<_>>();
            result.sort_unstable_by_key(|v| v.0);
            result
        };
        let before = inspect(&lods, 128., now);
        assert_eq!(before.len(), 2);
        let shift = |lods: &mut Tiles, delta, at| {
            let mut old = lods.retained.take().unwrap();
            assert!(old.follow(delta, (0, 0), at));
            let mut partial = std::mem::take(lods);
            old.carry_donors(&mut partial, delta, -192, 640, at);
            lods.retained = Some(old);
            partial
        };
        assert!(shift(&mut lods, 128, now).is_empty());
        lods.prepare_window_draws(16);
        assert_eq!(inspect(&lods, 0., now), before);
        let rebased = carried_key(donor, 640).unwrap();
        assert_eq!(rebased.dy, 0);
        assert_eq!(lods.get_drawn_mut(&rebased).unwrap().cull_slot, 2);
        assert!(lods.get(&far).is_none());
        assert_eq!(lods.get_drawn(&far.into()).unwrap().cull_slot, 1);
        let mut next = gpu(3, now);
        next.shown = Some(now);
        next.bounds.min.y -= 128.;
        next.bounds.max.y -= 128.;
        lods.vertical.insert(donor, next);
        assert!(shift(&mut lods, -128, now).is_empty());
        assert!(inspect(&lods, 128., now).iter().any(|v| v.0 == 2));
        lods.vertical.insert(donor, gpu(4, now));
        let retired = shift(&mut lods, 128, now + FADE);
        assert_eq!(retired.active_len(), 2);
        assert_eq!(
            inspect(&lods, 0., now + FADE)
                .iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            [1, 4]
        );
        assert_eq!(lods.retained.as_ref().unwrap().donors.len(), 1);
    }

    #[test]
    fn maxless_straddling_an_incoming_band_keeps_both_halves() {
        let tile = TileKey {
            level: 3,
            x: -1,
            z: -3,
        };
        let key = carried_key(DrawKey::checked(tile, -640).unwrap(), 640).unwrap();
        let at = |y| Bounds {
            min: Vec3::new(0., y, 0.),
            max: Vec3::new(16., y + 16., 16.),
        };
        let covered = |y, available: &[DrawKey]| {
            receivers(key, at(y), 768, -192, 640)
                .is_some_and(|span| span.covered(|k| available.contains(&k)))
        };
        let bottom = DrawKey::checked(tile, -1280).unwrap();
        let top = DrawKey::checked(tile, -640).unwrap();
        assert!(covered(-80., &[bottom]));
        assert!(covered(-64., &[top]));
        assert!(!covered(-72., &[bottom]));
        assert!(!covered(-72., &[top]));
        assert!(covered(-72., &[top, bottom]));
        let mut available = vec![top];
        for x in -2..=-1 {
            for z in -6..=-5 {
                assert!(!covered(-72., &available));
                available.push(DrawKey::checked(TileKey { x, z, level: 2 }, -1280).unwrap());
            }
        }
        assert!(covered(-72., &available));
        assert!(!covered(-72., &available[1..]));
    }

    #[test]
    fn maxless_window_draws_follow_reversals_compaction_and_the_live_water_mesh() {
        let now = Instant::now();
        let mut tiles = Tiles::default();
        let bounds = Bounds {
            min: Vec3::ZERO,
            max: Vec3::splat(16.),
        };
        let key = |y| edge_key((1, y, 2), y * 16, 0, 0);
        for i in 0..4 {
            let mut mesh = crate::gfx::tests::section(i + 2, 1, None);
            mesh.page = 3;
            mesh.start = u64::from(i) * 128;
            mesh.packed = i == 3;
            mesh.sorted_indices = Some((1, 72));
            if i == 2 {
                mesh.animated_layers = Box::new([17]);
            }
            tiles
                .vertical
                .insert(key(i as i32), Tile::vertical(mesh, bounds, i, now));
        }
        tiles.retain_scene(128, (0, 0), 20, 256, CONSERVATIVE);
        tiles.prepare_window_draws(2);
        // First replace an edge with a slot outside the cached prefix.
        let old = tiles.retained.as_mut().unwrap();
        old.remove_edge(&key(0)).unwrap();
        assert_eq!(old.draws[0].slot, 3);
        tiles.prepare_window_draws(2);
        // Then remove an edge when the cache covers every slot.
        let old = tiles.retained.as_mut().unwrap();
        old.remove_edge(&key(1)).unwrap();
        let relocated = &mut old.scene.vertical[&key(3)].mesh;
        relocated.page = 8;
        relocated.start = 256;
        tiles.refresh_window_page(3);
        let mut visible = vec![];
        tiles.visible(
            DVec3::ZERO,
            &Frustum::boxed(Vec3::splat(-500.), Vec3::splat(500.)),
            now,
            &mut visible,
        );
        assert_eq!(visible.len(), 2);
        for v in &visible {
            let draw = tiles.window_draw(v).unwrap();
            let expected = &tiles[&v.key];
            assert_eq!(draw.base, expected.mesh.solid_base());
            assert_eq!(draw.page, expected.mesh.page);
            assert_eq!(draw.bounds, expected.cull_bounds(0).unwrap());
            assert_eq!(draw.sides, expected.mesh.sides);
            assert!(draw.translucent);
            assert_eq!(draw.animated, expected.animated_layers().next().is_some());
            tiles.visible_tile_mut(v).mesh.sorted_indices = Some((9, 80));
            assert_eq!(tiles[&v.key].mesh.sorted_indices, Some((9, 80)));
        }
    }

    #[test]
    fn maxless_scene_handoff_preserves_camera_space_and_slot_identity() {
        let now = Instant::now();
        let upper = DrawKey {
            tile: KEY,
            dy: 640,
            incoming: false,
            section: false,
            carried: false,
        };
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
            lods.retain_scene(dy, (0, 0), 2, 48, CONSERVATIVE);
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
    fn maxless_reversal_only_retires_covered_sections_in_the_original_frame() {
        let now = Instant::now();
        for (direction, edge, nearby) in [(1, 8, 9), (-1, 31, 30)] {
            let mut scene: Tiles<u32> = Tiles::default();
            scene.retain_scene(direction * 256, (0, 0), 2, 48, CONSERVATIVE);
            let old = scene.retained.as_mut().unwrap();
            let column = (-1, 3);
            old.edges.insert(
                column,
                SectionMask::single(edge) | SectionMask::single(nearby),
            );
            assert!(
                old.replaced_edges(column, SectionMask::below(40), 40)
                    .is_empty()
            );
            assert!(old.follow(-direction * 128, (0, 0), now));
            let local = (edge as i32 - direction * 8) as usize;
            let uploaded = SectionMask::single(local);
            assert!(old.replaced_edges((0, 0), uploaded, 40).is_empty());
            assert_eq!(
                old.replaced_edges(column, uploaded, 40),
                SectionMask::single(edge)
            );
            assert!(old.replaced_edges(column, uploaded, 40).is_empty());
            assert_eq!(
                old.replaced_edges(column, !uploaded, 40),
                SectionMask::single(nearby)
            );
            assert!(old.edges.is_empty());
        }
    }

    #[test]
    fn maxless_held_column_fills_the_cutout_and_keeps_section_uvs_through_reversals() {
        let time = Instant::now();
        let mut scene = Tiles::default();
        scene.insert(KEY, tile(1, time));
        // An original Y=0 section leaves on the second climb. It must
        // coexist with the primary tile with the same numerical address.
        let edge = edge_key((0, 4, 0), -128, 256, 128);
        assert_eq!(edge.dy, 0);
        assert_ne!(edge, DrawKey::from(KEY));
        scene.vertical.insert(edge, tile(2, time));
        scene.retain_scene(256, (0, 0), 2, 48, CONSERVATIVE);
        let view = Frustum::boxed(Vec3::splat(-1000.), Vec3::splat(1000.));
        for shift in [256, 128, 0, -128] {
            let eye = DVec3::new(4., 193.5 - f64::from(shift), 4.);
            let mut visible = Vec::new();
            scene.visible(eye, &view, time, &mut visible);
            assert_eq!(visible.len(), 2);
            for v in visible {
                assert_eq!(v.origin, [-4., -193.5, -4.]);
                let (slot, step) = if v.key.section {
                    (2, crate::mesher::UV_STEPS)
                } else {
                    (1, crate::mesher::TILED_UV_STEPS)
                };
                assert_eq!(scene[&v.key].cull_slot, slot);
                assert_eq!(v.instance()[3], 1.0 / step);
            }
            assert!(scene.retained.as_mut().unwrap().follow(-128, (0, 0), time));
        }
        scene.retained.as_mut().unwrap().transition = Some(time);
        let mut leaving = Vec::new();
        scene.visible(DVec3::ZERO, &view, time + FADE * 2, &mut leaving);
        assert_eq!(leaving.len(), 2);
        for v in leaving {
            let (level, step) = if v.key.section {
                (1, crate::mesher::UV_STEPS)
            } else {
                (23, crate::mesher::TILED_UV_STEPS)
            };
            let packed = -v.instance()[3];
            assert_eq!(packed.floor() as u32, 129 * level + 129);
            assert_eq!(packed.fract(), 1.0 / step);
        }
    }

    #[test]
    fn maxless_handoff_overlaps_solid_terrain_and_uses_each_water_origin() {
        let start = Instant::now();
        let mut lods = Tiles::default();
        let above = DrawKey::checked(KEY, 640).unwrap();
        lods.insert(KEY, tile(1, start));
        lods.vertical.insert(above, tile(2, start));
        lods.retain_scene(-128, (0, 0), 2, 48, CONSERVATIVE);
        lods.insert(KEY, tile(3, start));
        lods.vertical.insert(above, tile(4, start));
        let old = lods.retained.as_mut().unwrap();
        assert!(!old.replaceable(true, start));
        let camera = DVec3::new(1.0, 193.75, -2.0);
        let view = Frustum::boxed(Vec3::splat(-1200.), Vec3::splat(1200.));
        for (time, outgoing_solid) in [(start + FADE / 2, true), (start + FADE * 3 / 2, false)] {
            let mut visible = Vec::new();
            lods.visible(camera, &view, time, &mut visible);
            visible.sort_unstable_by_key(|v| lods[&v.key].cull_slot);
            assert_eq!(visible.len(), 4);
            let retained = lods.presentation(camera).1;
            for (n, v) in visible.iter().enumerate() {
                let slot = n as u32 + 1;
                assert_eq!(lods.visible_tile(v).cull_slot, slot);
                assert_eq!(lods.get_drawn_mut(&v.key).unwrap().cull_slot, slot);
                assert_eq!(v.key.incoming, n >= 2);
                assert_eq!(v.old, n < 2);
                assert_eq!(v.fade == 0, (n < 2) == outgoing_solid);
                if v.fade != 0 {
                    assert_eq!((v.fade - 1) / 129, 23);
                }
                let eye = v.key.eye(camera, retained);
                assert_eq!(eye.y, if n < 2 { 65.75 } else { 193.75 });
                assert_eq!(
                    v.origin,
                    (DVec3::from(v.key.origin().map(f64::from)) - eye)
                        .as_vec3()
                        .to_array()
                );
            }
        }
    }

    #[test]
    fn maxless_trailing_cutout_tracks_original_heights_through_reversals() {
        let mut scene = Tiles::<u32>::default();
        scene.retain_scene(128, (0, 0), 2, 48, CONSERVATIVE);
        let old = scene.retained.as_mut().unwrap();
        let column = (-32, 3);
        old.openings.insert(
            column,
            SectionMask::single(3) | SectionMask::single(14) | SectionMask::single(39),
        );
        assert_eq!(
            old.open_sections(column, 40).iter().collect::<Vec<_>>(),
            [6, 31]
        );
        assert!(old.open_sections((-31, 3), 40).is_empty());
        assert_eq!(old.open_sections_at(column, 40, 0), old.openings[&column]);
        assert!(old.follow(-128, (1, 1), Instant::now()));
        assert!(old.follow(-128, (2, 2), Instant::now()));
        assert_eq!(
            old.open_sections(column, 40).iter().collect::<Vec<_>>(),
            [11, 22]
        );
        assert_eq!(
            scene
                .required_edges(column, 40, -128)
                .iter()
                .collect::<Vec<_>>(),
            [3, 14, 39]
        );
        assert_eq!(
            scene
                .required_edges(column, 40, 128)
                .iter()
                .collect::<Vec<_>>(),
            [19, 30]
        );
    }

    #[test]
    fn maxless_continuous_diagonal_keeps_the_original_scene_until_covered() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        lods.insert(KEY, tile(1, now));
        lods.retain_scene(128, (0, 0), 1, 24, CONSERVATIVE);
        let old = lods.retained.as_mut().unwrap();
        for i in 1..=32 {
            let at = now + Duration::from_millis(i as u64 * 500);
            assert!(old.observe((i, -i)));
            assert!(!old.replaceable(false, at));
            if i % 8 == 0 {
                assert!(old.follow(128, (i, -i), at));
            }
        }
        assert!(!old.observe((41, -32)));
        assert!(!old.observe((32, -41)));
        assert_eq!(old.shift, 640);
        assert_eq!(old.scene.active_len(), 1);
        assert_eq!(old.last_center, (32, -32));
    }

    #[test]
    fn maxless_rapid_shifts_keep_one_bounded_scene_until_replacements_are_drawn() {
        let now = Instant::now();
        let mut lods = Tiles::default();
        lods.insert(KEY, tile(1, now));
        lods.retain_scene(128, (2, 3), 1, 24, CONSERVATIVE);
        let late = now + Duration::from_secs(20);
        let eye = DVec3::new(32., 80., 48.);
        for (delta, strides, expected) in [(128, 31, 4096), (-128, 64, -4096), (128, 32, 0)] {
            for _ in 0..strides {
                let old = lods.retained.as_mut().unwrap();
                assert!(!old.replaceable(false, late));
                let overlap = old.shift.unsigned_abs() < 640;
                assert!(old.follow(delta, (3, 3), late));
                assert_eq!(lods.carries_sections(delta, 40), overlap);
            }
            let (scene, camera) = lods.presentation(eye);
            assert_eq!(camera, eye + DVec3::Y * f64::from(expected));
            assert_eq!(scene.active_len(), 1);
            assert!(scene.retained.is_none());
        }
        let old = lods.retained.as_mut().unwrap();
        assert!(!old.follow(-128, (12, 3), late));
        assert_eq!(old.shift, 0);
        assert!(old.follow(-128, (2, 3), late));
        assert!(!old.replaceable(true, late));
        assert!(!old.replaceable(false, late + FADE));
        assert!(!old.follow(-128, (2, 3), late + FADE));
        assert!(old.replaceable(true, late + 2 * FADE));
        assert!(old.scene.retained.is_none());
        lods.insert(KEY, tile(2, now));
        let mut slots: Vec<_> = lods.into_tiles().map(|tile| tile.cull_slot).collect();
        slots.sort_unstable();
        assert_eq!(slots, [1, 2]);
    }
}
