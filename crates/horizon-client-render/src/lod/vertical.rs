//! Optional views above and below a sliding simulation window. These tiles
//! remain separate from the horizontal quadtree: a near column covers only
//! the central 640 blocks and an observed chunk can replace only that part.
//! Each job samples up to four tiles and any bordering liquid contacts
//! from a read-only neighboring slice.
mod shore;

use super::{
    CELLS, Column, FxHashMap, FxHashSet, Lod, LodSampler, LodSource, SectionMesh, TileKey,
    WorkerContext, mesh,
};
use crate::{chunk::LevelShape, gfx::Renderer};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, VecDeque},
    ops::Range,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// The simulation grants a view of specific offsets until a change of writers.
/// Readers and queued replies never keep that grant alive. Only the worker
/// opens a band. Global heights stay out of the renderer and its cache keys.
#[derive(Clone)]
pub struct VerticalSource {
    scope: Weak<()>,
    bands: Vec<Band>,
    open: Arc<OpenBand>,
}

type OpenBand = dyn Fn(i32, Range<i32>) -> Option<Arc<dyn LodSource>> + Send + Sync;

#[derive(Clone)]
struct Band {
    dy: i32,
    visible: Range<i32>,
    cuts: mesh::CutPlanes,
}

const BANDS: [i32; 4] = [-2, -1, 1, 2];

fn bands(shape: LevelShape, visible: impl Fn(i32) -> Range<i32>) -> Vec<Band> {
    BANDS
        .into_iter()
        .filter_map(|index| {
            let dy = index * shape.height;
            let range = visible(dy);
            if range.is_empty() || range.start < shape.min_y || range.end > shape.max_y() {
                return None;
            }
            Some(Band {
                dy,
                cuts: mesh::CutPlanes {
                    bottom: (range.start != shape.min_y).then_some(range.start as i16),
                    top: (range.end != shape.max_y()).then_some(range.end as i16),
                },
                visible: range,
            })
        })
        .collect()
}

impl VerticalSource {
    pub fn new(
        scope: &Arc<()>,
        shape: LevelShape,
        visible: impl Fn(i32) -> Range<i32>,
        open: impl Fn(i32, Range<i32>) -> Option<Arc<dyn LodSource>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            scope: Arc::downgrade(scope),
            bands: bands(shape, visible),
            open: Arc::new(open),
        }
    }

    fn current(&self) -> bool {
        self.scope.strong_count() != 0
    }

    fn band(&self, dy: i32) -> Option<&Band> {
        if !self.current() {
            return None;
        }
        self.bands.iter().find(|band| band.dy == dy)
    }
}

// Addresses are cheap. A frame may admit a run of small or empty tiles
// while the worker is still bounded by the actual geometry it can stage.
const AHEAD: usize = 64;
const NEAR_AHEAD: usize = 4;
const MAX_CHUNKS: u32 = 64;
const MAX_QUADS: usize = 4096;
const CAMERA_STEP: [i32; 3] = [64, 32, 64];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Piece {
    key: TileKey,
    dy: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    at: [i32; 3],
    radius: i32,
    reduced: bool,
}

impl View {
    fn new(camera: [f64; 3], distance: u32, reduced: bool) -> Self {
        let at = std::array::from_fn(|i| {
            let step = CAMERA_STEP[i];
            (camera[i].floor() as i32).div_euclid(step) * step
        });
        Self {
            at,
            radius: distance.min(MAX_CHUNKS) as i32 * 16,
            reduced,
        }
    }

    /// Minimum distance from this camera cell to an interval of blocks. The
    /// cell, not just its middle, is covered until we plan again.
    fn gap(&self, axis: usize, start: i32, length: i32) -> i64 {
        let a = i64::from(self.at[axis]);
        let b = i64::from(start);
        (b - a - i64::from(CAMERA_STEP[axis]))
            .max(a - b - i64::from(length))
            .max(0)
    }

    fn plan(&self, shape: LevelShape, bands: &[Band]) -> Vec<Piece> {
        let mut targets = Vec::new();
        let rr = i64::from(self.radius).pow(2);
        for band in bands {
            let dy = band.dy;
            let range = &band.visible;
            let yy = self
                .gap(1, range.start + dy, range.end - range.start)
                .pow(2);
            if yy >= rr {
                continue;
            }
            // At most sixteen tile widths across the diameter. The second
            // layer is already at least a full slice away.
            let level = if dy.abs() == 2 * shape.height || self.reduced {
                4
            } else if self.radius > 512 {
                3
            } else {
                2
            };
            let width = 16 << level;
            let range = |i: usize| {
                let start = self.at[i].saturating_sub(self.radius);
                let end = self.at[i]
                    .saturating_add(CAMERA_STEP[i] - 1)
                    .saturating_add(self.radius);
                start.div_euclid(width)..=end.div_euclid(width)
            };
            for x in range(0) {
                let xx = self.gap(0, x * width, width).pow(2);
                for z in range(2) {
                    let dd = xx + yy + self.gap(2, z * width, width).pow(2);
                    if dd < rr {
                        targets.push((
                            dd,
                            Piece {
                                key: TileKey { x, z, level },
                                dy,
                            },
                        ));
                    }
                }
            }
        }
        targets.sort_unstable_by_key(|(dist, p)| (*dist, p.dy, p.key.x, p.key.z));
        targets.into_iter().map(|(_, p)| p).collect()
    }
}

// A split replaces a single leaf with four. Narrow views can spend the
// same sixteen splits along the aim ray, down to a one-block stride.
const MAX_SPLITS: usize = 16;
// A steep view sees both decks through the gaps between islands. Leave
// room for the normal peripheral ring while tracing the aim through both.
// At 110 degrees the ground stretches across the first 16-tile
// diameter. Budget for a disk of roots plus the central ray. Keep the
// per-frame drain unchanged, with at most three extra leaves per split.
const DOWN_SPLITS: usize = 224;
// Keep a focused replacement atomic, even when the producer is ahead.
// Leave room for a second group while the first awaits its frame. This
// changes neither the one-millisecond drain nor the near-stream job limit.
const MAX_GROUP_QUADS: usize = 4 * MAX_QUADS;
const MAX_STAGED_QUADS: usize = 2 * MAX_GROUP_QUADS;
type Detail = FxHashMap<Piece, Splits>;

/// The coarsest footprint has level four. Its internal quadtree nodes
/// fit in 85 bits, numbered from zero in breadth-first order. No heap
/// allocation or world height is needed to describe a view's leaves.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Splits(u128);

impl Splits {
    const BASE: Self = Self(0);
    const FIRST: Self = Self(1);

    fn has(self, node: usize) -> bool {
        node < 85 && self.0 & (1u128 << node) != 0
    }

    // A complete deeper path can exceed an atomic group's geometry
    // budget. Replace one leaf with four children at a time, so even
    // four maximum-density tiles fit. Never drop an unchanged sibling.
    fn toward(self, target: Self) -> Self {
        if self == target || target == Self::BASE || target == Self::FIRST {
            return target;
        }
        let mut remove = self.0 & !target.0;
        if remove == 0 {
            // Breadth-first numbering puts every parent before its children.
            let next = (target.0 & !self.0).trailing_zeros();
            return Self(self.0 | (1u128 << next));
        }
        // Coarsening one node introduces at most one new parent. Remove
        // descendants first so every intermediate tree is complete.
        let mut next = self.0;
        for _ in 0..4 {
            let bit = 1u128 << remove.ilog2();
            next &= !bit;
            remove &= !bit;
            if remove == 0 {
                break;
            }
        }
        Self(next)
    }
}

/// The projection in the owning player's viewport. Use vertical FOV, not
/// the desktop dimensions, to derive projected error. Angles are binned so
/// a small mouse movement doesn't churn a stationary view's request queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Focus {
    eye: Option<[i32; 3]>,
    dir: [i32; 3],
    tangent: i32,
    focal_px: i32,
    narrow: bool,
}

impl Focus {
    pub fn new(yaw: f32, pitch: f32, fov: f32, extent: [u32; 2]) -> Option<Self> {
        if !yaw.is_finite()
            || !pitch.is_finite()
            || !fov.is_finite()
            || !(0.0..180.0).contains(&fov)
            || fov == 0.
            || extent.contains(&0)
        {
            return None;
        }
        let bin = (fov / 16.).clamp(0.125, 4.);
        let angle = |v: f32| ((v / bin).round() * bin).to_radians();
        let (ys, yc) = angle(yaw).sin_cos();
        let (ps, pc) = angle(pitch.clamp(-90., 90.))
            .clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2)
            .sin_cos();
        let [w, h] = extent.map(|i| i as f32);
        let half = ((fov * 2.).round().max(1.) / 4.).to_radians().min(1.56);
        let radius = half.tan() * (w / h).hypot(1.);
        Some(Self {
            eye: None,
            dir: [-ys * pc, -ps, yc * pc].map(|v| (v * 4096.).round() as i32),
            tangent: ((radius + 0.05) * 4096.).round() as i32,
            focal_px: (0.5 * h / half.tan()).round() as i32,
            narrow: half.tan() < 0.25,
        })
    }

    /// Coverage moves in large cells. A magnified ray at the edge of
    /// such a cell can miss a whole island if cast from its centre.
    pub fn from_eye(mut self, camera: [f64; 3]) -> Self {
        let step = if self.narrow || self.looking_down() {
            4.
        } else {
            16.
        };
        if camera.iter().all(|v| v.is_finite()) {
            self.eye = Some(camera.map(|v| ((v / step).round() * step) as i32));
        }
        self
    }

    fn looking_down(self) -> bool {
        // Wide views expose the next band well before facing straight
        // down. Leave near-horizontal flight and narrow zoom unchanged.
        !self.narrow && self.dir[1] <= -2896
    }

    /// Nearest point on the aim ray to this vertical column, limited to
    /// the rows that this viewer can actually read. A band can be much
    /// taller than a tile, so a single sphere around it over-refines.
    fn score(self, view: View, p: Piece, band: &Band, held: bool) -> Option<(bool, i64)> {
        let [x, _, z] = p.key.origin();
        let width = p.key.size() as f64;
        let eye = self.eye.map_or_else(
            || std::array::from_fn(|i| f64::from(view.at[i]) + 0.5 * f64::from(CAMERA_STEP[i])),
            |at| at.map(f64::from),
        );
        let [dx, dy, dz] = self.dir.map(|v| f64::from(v) / 4096.);
        let x = f64::from(x) + 0.5 * width - eye[0];
        let z = f64::from(z) + 0.5 * width - eye[2];
        let lo = f64::from(band.visible.start + p.dy) - eye[1];
        let hi = f64::from(band.visible.end + p.dy) - eye[1];
        let along =
            ((x * dx + z * dz) / (dx * dx + dz * dz).max(1e-6)).clamp(0., f64::from(view.radius));
        let y = (along * dy).clamp(lo, hi);
        let depth = x * dx + y * dy + z * dz;
        let dist2 = x * x + y * y + z * z;
        let miss = (dist2 - depth * depth).max(0.).sqrt();
        let reach = width * 0.71 + depth.max(0.) * f64::from(self.tangent) / 4096.;
        if depth <= 0. || miss > reach * if held { 1.25 } else { 1. } {
            return None;
        }
        // At steep pitch the closest point to the ray can be the
        // *bottom* of the preview. Project the cell at its near face as
        // well, or the same island loses detail on one side of the aim.
        let near = if self.looking_down() && hi < 0. {
            depth.min((x * dx + hi * dy + z * dz).max(-0.5 * hi))
        } else {
            depth
        };
        let error = f64::from(self.focal_px) * (width / CELLS as f64) / near.max(1.);
        if error < if held { 1. } else { 1.5 } {
            return None;
        }
        // At a four-tile junction all touching corners need the same
        // opportunity. Looking straight down at normal FOV can magnify
        // a nearby island as much as zooming into a distant one.
        Some((
            (self.narrow || self.looking_down()) && miss <= width * 0.71,
            (error * if held { 1.2 } else { 1. } * 1024. / (1. + miss / width)) as i64,
        ))
    }
}

impl Piece {
    /// Emit just the new leaves of a footprint. On a small aim change,
    /// unchanged children keep both their GPU allocation and their mesh.
    /// Supplying the arguments in reverse lists just the leaves to retire.
    fn parts(self, next: Splits, prior: Option<Splits>) -> Vec<Self> {
        fn visit(
            piece: Piece,
            node: usize,
            next: Splits,
            prior: Option<Splits>,
            out: &mut Vec<Piece>,
        ) {
            let was_split = prior.is_some_and(|p| p.has(node));
            if next.has(node) {
                debug_assert!(piece.key.level > 0);
                let prior = prior.filter(|_| was_split);
                for (i, key) in piece.key.children().into_iter().enumerate() {
                    visit(Piece { key, ..piece }, 4 * node + i + 1, next, prior, out);
                }
            } else if prior.is_none() || was_split {
                out.push(piece);
            }
        }
        let mut out = Vec::with_capacity(1 + 3 * next.0.count_ones() as usize);
        visit(self, 0, next, prior, &mut out);
        out
    }

    fn retire(self, renderer: &mut Renderer, prior: Splits, keep: Option<Splits>) {
        for part in self.parts(prior, keep) {
            renderer.remove_vertical_lod(part.key, part.dy);
        }
    }
}

fn refinement_set(
    view: View,
    focus: Option<Focus>,
    plan: &[Piece],
    bands: &[Band],
    held: &Detail,
) -> Detail {
    let Some(focus) = focus.filter(|_| !view.reduced) else {
        return Detail::default();
    };
    // Score roots once. A split introduces at most four more candidates.
    // For ordinary flight, keep the broad first step across the view.
    let down = focus.looking_down();
    let mut ranked = BinaryHeap::new();
    let score = |index: usize, node: usize, key: TileKey| {
        let piece = plan[index];
        let band = bands.iter().find(|b| b.dy == piece.dy)?;
        let keep = held.get(&piece).is_some_and(|s| s.has(node));
        let priority = focus.score(view, Piece { key, ..piece }, band, keep)?;
        Some((priority, Reverse(index), Reverse(node), key))
    };
    for (index, piece) in plan.iter().enumerate() {
        if let Some(item) = score(index, 0, piece.key) {
            ranked.push(item);
        }
    }
    let mut result = Detail::default();
    // Spread the extra work over a tilt. One degree at the threshold
    // should not switch the entire lower view to the maximum budget.
    let limit = if down {
        let tilt = (-focus.dir[1] - 2896).clamp(0, 1024) as usize;
        MAX_SPLITS + (DOWN_SPLITS - MAX_SPLITS) * tilt / 1024
    } else {
        MAX_SPLITS
    };
    for _ in 0..limit {
        let Some((_, Reverse(index), Reverse(node), key)) = ranked.pop() else {
            break;
        };
        debug_assert!(node < 85 && key.level > 0 && key.level <= 4);
        result.entry(plan[index]).or_default().0 |= 1u128 << node;
        if (focus.narrow || down) && key.level > 1 {
            for (i, child) in key.children().into_iter().enumerate() {
                if let Some(item) = score(index, 4 * node + i + 1, child) {
                    ranked.push(item);
                }
            }
        }
    }
    result
}

fn job_limit(loading: bool) -> usize {
    // The near streamer has priority. Continuous flight must still be
    // able to cover the next band instead of waiting for a stationary frame.
    if loading { NEAR_AHEAD } else { AHEAD }
}

fn take_next(
    queue: &mut VecDeque<Piece>,
    priority: &mut Vec<Piece>,
    loaded: &FxHashSet<Piece>,
    loading: bool,
    refining: usize,
    turn: u64,
) -> Option<Piece> {
    // A continuous climb can add a new peripheral tile on every update.
    // Allow a single focused upgrade every eight turns even then. The
    // next turn still belongs to the oldest eligible coverage job.
    let focus_turn = turn % 8 == 2 && refining == 0;
    let covering = refining >= NEAR_AHEAD
        || (loading && !focus_turn && queue.iter().any(|p| !loaded.contains(p)));
    let eligible = |p: &Piece| !covering || !loaded.contains(p);
    if turn % 4 != 3 {
        // Leave the magnified targets in priority order when all four
        // refinement slots are busy. Base coverage can still dispatch.
        while let Some(index) = priority.iter().rposition(eligible) {
            let wanted = priority.remove(index);
            if let Some(i) = queue.iter().position(|p| *p == wanted) {
                return queue.remove(i);
            }
        }
    }
    let i = queue.iter().position(eligible)?;
    queue.remove(i)
}
struct Request {
    refine: Splits,
    from: Option<Splits>,
    piece: Piece,
    plan: u64,
    looks: u8,
    shader_pack: bool,
    leaf_faces: u8,
    smooth_lighting: bool,
    biome_blend: u8,
}

struct ResultTile {
    quads: usize,
    piece: Piece,
    plan: u64,
    refine: Splits,
    from: Option<Splits>,
    meshes: Option<Vec<(Piece, SectionMesh)>>,
}

#[derive(Default)]
struct BandSamplers {
    plan: u64,
    bands: FxHashMap<i32, Option<Box<dyn LodSampler>>>,
}

impl BandSamplers {
    fn get(
        &mut self,
        plan: u64,
        dy: i32,
        open: impl FnOnce() -> Option<Box<dyn LodSampler>>,
    ) -> Option<&mut (dyn LodSampler + 'static)> {
        // Jobs arrive in plan order. A successful reader belongs to the
        // immutable origin, but an open error belongs only to this plan.
        if self.plan != plan {
            self.bands.retain(|_, sampler| sampler.is_some());
            self.plan = plan;
        }
        self.bands.entry(dy).or_insert_with(open).as_deref_mut()
    }
}

/// One producer with one bounded work item. Charge the completed result
/// before publishing it, so a small zoom refinement need not wait for the
/// entire previous frame's geometry to be returned.
/// The render thread never blocks. A refund is sent only for nonempty
/// geometry, so at most MAX_STAGED_QUADS messages can accumulate.
struct Staging {
    free: usize,
    refunds: mpsc::Receiver<usize>,
}

impl Staging {
    fn new() -> (Self, mpsc::Sender<usize>) {
        let (tx, refunds) = mpsc::channel();
        (
            Self {
                free: MAX_STAGED_QUADS,
                refunds,
            },
            tx,
        )
    }

    fn charge(&mut self, quads: usize) -> Option<()> {
        debug_assert!(quads <= MAX_GROUP_QUADS);
        while self.free < quads {
            self.free += self.refunds.recv().ok()?;
            debug_assert!(self.free <= MAX_STAGED_QUADS);
        }
        self.free -= quads;
        Some(())
    }
}

/// Return space after use, including a cancelled or superseded upload.
struct Refund<'a>(&'a mpsc::Sender<usize>, usize);

impl Drop for Refund<'_> {
    fn drop(&mut self) {
        if self.1 > 0 {
            let _ = self.0.send(self.1);
        }
    }
}

/// Retire the channel before joining. A worker is never more than one
/// in-progress grid away from stopping, even after a large teleport.
struct Worker {
    jobs: Option<mpsc::SyncSender<Request>>,
    finished: mpsc::Receiver<ResultTile>,
    refunds: Option<mpsc::Sender<usize>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Worker {
    fn start(
        source: VerticalSource,
        context: Arc<WorkerContext>,
        previous: Arc<super::reuse::Previous>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Request>(AHEAD);
        let (done, finished) = mpsc::channel();
        let (mut stage, refunds) = Staging::new();
        let stop = Arc::new(AtomicBool::new(false));
        let quit = stop.clone();
        let handle = thread::Builder::new()
            .name("Vertical terrain".into())
            .spawn(move || {
                horizon_threads::far_terrain_current();
                let mut samplers = BandSamplers::default();
                let mut mesher = mesh::Mesher::new(true);
                let mut shore = shore::Grids::default();
                let registry = context.assets.registry;
                let liquids: Vec<bool> = (0..registry.len())
                    .map(|id| {
                        registry
                            .state(horizon_world::registry::BlockStateId(id as u32))
                            .is_some_and(|s| mesh::fluid_kind(&s.name) != 0)
                    })
                    .collect();
                while !quit.load(Ordering::Acquire) {
                    let request = match rx.recv_timeout(horizon_threads::RELEASE_POLL) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            horizon_threads::release_if_asked();
                            continue;
                        }
                    };
                    let capacity = if request.refine == Splits::BASE {
                        MAX_QUADS
                    } else {
                        MAX_GROUP_QUADS
                    };
                    if quit.load(Ordering::Acquire) {
                        break;
                    }
                    let piece = request.piece;
                    let Some(band) = source.band(piece.dy) else {
                        break;
                    };
                    let sampler = samplers.get(request.plan, piece.dy, || {
                        (source.open)(piece.dy, band.visible.clone()).map(|owner| owner.sampler())
                    });
                    mesher.window = Some(band.cuts);
                    mesher.looks = request.looks;
                    mesher.shader_pack = request.shader_pack;
                    mesher.leaf_faces = request.leaf_faces;
                    mesher.smooth_lighting = request.smooth_lighting;
                    mesher.biome_blend = request.biome_blend;
                    let mut quads_left = capacity;
                    let meshes = sampler.and_then(|sampler| {
                        let parts = piece.parts(request.refine, request.from);
                        let mut result = Vec::with_capacity(parts.len());
                        for part in parts {
                            if !source.current() || quit.load(Ordering::Acquire) {
                                return None;
                            }
                            let mut mesh =
                                shore.build(part, sampler, &liquids, &quit, |columns, edges| {
                                    let refs: [&[super::Span]; CELLS * CELLS] =
                                        std::array::from_fn(|i| columns[i].spans.as_slice());
                                    let mesh = previous.build(
                                        &mut mesher,
                                        part.key,
                                        part.dy,
                                        &refs,
                                        &FxHashSet::default(),
                                        None,
                                        &context,
                                        edges,
                                        &[],
                                    );
                                    ((mesh.solid.len() + mesh.translucent.len()) / 4 <= MAX_QUADS)
                                        .then_some(mesh)
                                })?;
                            if mesh.far_match.is_none() {
                                mesh.sort_solid_for_lod();
                                super::packed::lay_out(&mut mesh);
                                if !mesher.shader_pack && mesher.looks == 0 {
                                    mesh.prepare_far_copy();
                                }
                            }
                            let count = mesh.far_match.as_ref().map_or_else(
                                || (mesh.solid.len() + mesh.translucent.len()) / 4,
                                |m| m.prior.solid_quads + m.prior.water.len() / 4,
                            );
                            quads_left = quads_left.checked_sub(count)?;
                            result.push((part, mesh));
                        }
                        Some(result)
                    });
                    let quads = if meshes.is_some() {
                        capacity - quads_left
                    } else {
                        0
                    };
                    if stage.charge(quads).is_none() || quit.load(Ordering::Acquire) {
                        break;
                    }
                    let result = ResultTile {
                        quads,
                        piece,
                        plan: request.plan,
                        refine: request.refine,
                        from: request.from,
                        meshes,
                    };
                    if !source.current() || done.send(result).is_err() {
                        break;
                    }
                    horizon_threads::release_if_asked();
                }
            })?;
        Ok(Self {
            jobs: Some(tx),
            finished,
            refunds: Some(refunds),
            stop,
            handle: Some(handle),
        })
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake both possible waits before joining the worker.
        self.refunds.take();
        self.jobs.take();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.handle.take() {
            let _ = thread.join();
        }
    }
}

/// In an unusually dense tile, merge adjacent columns with the same
/// volume reduction used for saved terrain. Retain vertical layers.
fn coarser(columns: &[Column; CELLS * CELLS], width: usize) -> Vec<Column> {
    let mut result = vec![Column::default(); CELLS * CELLS];
    for z in (0..CELLS).step_by(width) {
        for x in (0..CELLS).step_by(width) {
            let reduced = Column::reduced(columns, x, z, width);
            for dz in z..z + width {
                result[dz * CELLS + x..dz * CELLS + x + width].fill(reduced.clone());
            }
        }
    }
    result
}

pub(super) struct Vertical {
    pub(super) previous: Arc<super::reuse::Previous>,
    shape: LevelShape,
    source: VerticalSource,
    context: Arc<WorkerContext>,
    worker: Option<Worker>,
    view: Option<View>,
    focus: Option<Focus>,
    sharpen: Detail,
    refined: Detail,
    priority: Vec<Piece>,
    dispatched: u64,
    plan: u64,
    footprints: Vec<Piece>,
    wanted: FxHashSet<Piece>,
    loaded: FxHashSet<Piece>,
    failed: FxHashSet<Piece>,
    retry_base: FxHashSet<Piece>,
    queue: VecDeque<Piece>,
    pending: FxHashSet<Piece>,
}

impl Vertical {
    pub(super) fn stop(&mut self) {
        if let Some(worker) = self.worker.as_mut() {
            worker.stop();
        }
    }

    pub(super) fn new(
        shape: LevelShape,
        source: VerticalSource,
        context: Arc<WorkerContext>,
    ) -> Self {
        Self {
            shape,
            source,
            context,
            previous: Default::default(),
            worker: None,
            view: None,
            focus: None,
            sharpen: Detail::default(),
            refined: Detail::default(),
            priority: Vec::new(),
            dispatched: 0,
            plan: 0,
            footprints: Vec::new(),
            wanted: FxHashSet::default(),
            loaded: FxHashSet::default(),
            failed: FxHashSet::default(),
            retry_base: FxHashSet::default(),
            queue: VecDeque::new(),
            pending: FxHashSet::default(),
        }
    }

    fn replan(&mut self, view: View, focus: Option<Focus>, renderer: &mut Renderer) {
        if self.view == Some(view) && self.focus == focus {
            return;
        }
        // Mouse, spyglass and subcell eye movement can change focus many
        // times within the same coverage cell. Keep the sorted footprints,
        // live readers and already scheduled coverage in that case.
        let moved = self.view != Some(view);
        self.focus = focus;
        if moved {
            self.view = Some(view);
            self.plan = self.plan.wrapping_add(1);
            self.footprints = view.plan(self.shape, &self.source.bands);
            self.wanted = self.footprints.iter().copied().collect();
            self.retry_base.retain(|p| self.wanted.contains(p));
            self.loaded.retain(|piece| {
                if self.wanted.contains(piece) {
                    return true;
                }
                piece.retire(
                    renderer,
                    self.refined.remove(piece).unwrap_or_default(),
                    None,
                );
                false
            });
            self.failed.clear();
        }
        let plan = &self.footprints;
        let next_focus = refinement_set(view, focus, plan, &self.source.bands, &self.sharpen);
        if !moved && self.sharpen == next_focus {
            return;
        }
        self.sharpen = next_focus;
        // Preserve the oldest still-visible work across camera cell changes.
        // Every fourth pop takes the oldest one even during a long flight.
        let mut next = FxHashSet::default();
        let mut queue = VecDeque::new();
        for &piece in self.queue.iter().chain(plan.iter()) {
            if self.wanted.contains(&piece)
                && !self.pending.contains(&piece)
                && !self.failed.contains(&piece)
                && (!self.loaded.contains(&piece)
                    || self.sharpen.get(&piece) != self.refined.get(&piece))
                && next.insert(piece)
            {
                queue.push_back(piece);
            }
        }
        self.queue = queue;
        self.priority.clear();
        self.priority
            .extend(plan.iter().copied().filter(|p| next.contains(p)));
        // At the upper end of a window the nearest band can be behind
        // the falling player. Fill the visible side first, preserving
        // distance order within each class and the separate FIFO turn.
        let down = !view.reduced && focus.is_some_and(Focus::looking_down);
        self.priority.sort_by_key(|p| {
            let splits = self.sharpen.get(p);
            (
                down && p.dy > 0,
                down && !splits.is_some_and(|s| s.0.count_ones() > 1),
                splits.is_none(),
                self.loaded.contains(p),
            )
        });
        self.priority.reverse();
    }
    fn advance(
        &mut self,
        renderer: &mut Renderer,
        looks: u8,
        shader_pack: bool,
        leaf_faces: u8,
        smooth_lighting: bool,
        biome_blend: u8,
        loading: bool,
    ) -> bool {
        if self.worker.is_none() {
            if self.queue.is_empty() {
                return true;
            }
            self.worker = match Worker::start(
                self.source.clone(),
                self.context.clone(),
                self.previous.clone(),
            ) {
                Ok(worker) => Some(worker),
                Err(e) => {
                    log::warn!("Cannot start vertical terrain worker: {e}");
                    return false;
                }
            };
        }
        let worker = self.worker.as_ref().unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1) {
            let ResultTile {
                quads,
                piece,
                plan,
                refine,
                from,
                meshes,
            } = match worker.finished.try_recv() {
                Ok(item) => item,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            };
            let _refund = Refund(worker.refunds.as_ref().unwrap(), quads);
            self.pending.remove(&piece);
            if !self.wanted.contains(&piece) || !self.source.current() {
                continue;
            }
            let prior = self.refined.get(&piece).copied().unwrap_or_default();
            let desired = self.sharpen.get(&piece).copied().unwrap_or_default();
            let live = self.loaded.contains(&piece).then_some(prior);
            if from != live {
                // The footprint left and returned while this difference
                // was in flight. The omitted children no longer exist.
                self.queue.push_back(piece);
                continue;
            }
            if live == Some(desired) {
                // The player let go of zoom or turned away before the reply.
                continue;
            }
            let published = meshes.is_some_and(|meshes| {
                for (part, mesh) in &meshes {
                    if !self.source.current()
                        || !renderer.upload_vertical_lod(part.key, part.dy, mesh)
                    {
                        // Only attempted leaves go away. Common siblings
                        // and the old parent are still valid.
                        piece.retire(renderer, refine, from);
                        return false;
                    }
                }
                true
            });
            if published {
                if live.is_some() && prior != refine {
                    piece.retire(renderer, prior, Some(refine));
                }
                self.loaded.insert(piece);
                if refine != Splits::BASE {
                    self.refined.insert(piece, refine);
                } else {
                    self.refined.remove(&piece);
                }
                if desired != refine {
                    self.queue.push_back(piece);
                    if desired != Splits::BASE {
                        self.priority.push(piece);
                    }
                }
            } else if live.is_none() && refine != Splits::BASE {
                // A direct first split could not be read or uploaded.
                // Fall back to ordinary base coverage before retrying detail.
                self.retry_base.insert(piece);
                self.queue.push_front(piece);
                self.priority.push(piece);
            } else if plan != self.plan || (live.is_some() && refine != prior.toward(desired)) {
                // A changed plan or next step warrants another try. A
                // failed intermediate step would otherwise loop forever.
                self.queue.push_back(piece);
            } else if !self.loaded.contains(&piece) {
                // A failed upgrade leaves its complete parent visible.
                self.failed.insert(piece);
            }
        }
        // A job stays pending through sampling, meshing AND the reply queue.
        let mut refining = self
            .pending
            .iter()
            .filter(|p| self.loaded.contains(*p))
            .count();
        while self.pending.len() < job_limit(loading) {
            let Some(piece) = take_next(
                &mut self.queue,
                &mut self.priority,
                &self.loaded,
                loading,
                refining,
                self.dispatched,
            ) else {
                break;
            };
            let from = self
                .loaded
                .contains(&piece)
                .then(|| self.refined.get(&piece).copied().unwrap_or_default());
            let desired = self.sharpen.get(&piece).copied().unwrap_or_default();
            let refine = match from {
                Some(prior) => prior.toward(desired),
                None if self.retry_base.remove(&piece) => Splits::BASE,
                // Avoid building a coarse root only to discard it on
                // the next pass through the central ray. Other roots
                // retain the cheap first pass for broad coverage.
                None if desired.0.count_ones() > 1
                    && self.focus.is_some_and(Focus::looking_down) =>
                {
                    Splits::FIRST
                }
                None => Splits::BASE,
            };
            refining += usize::from(from.is_some());
            self.dispatched = self.dispatched.wrapping_add(1);
            let request = Request {
                piece,
                refine,
                from,
                plan: self.plan,
                looks,
                shader_pack,
                leaf_faces,
                smooth_lighting,
                biome_blend,
            };
            if worker.jobs.as_ref().unwrap().try_send(request).is_err() {
                return false;
            }
            self.pending.insert(piece);
        }
        true
    }
    fn revoke(&mut self, renderer: &mut Renderer) {
        if self.view.take().is_some() {
            self.stop();
            self.footprints.clear();
            self.wanted.clear();
            self.loaded.clear();
            self.failed.clear();
            self.retry_base.clear();
            self.pending.clear();
            self.queue.clear();
            self.sharpen.clear();
            self.refined.clear();
            self.priority.clear();
            self.focus = None;
            renderer.clear_vertical_lods();
        }
    }
}

impl Lod {
    /// Refresh only the adjacent readers. A guest changing altitude does
    /// not invalidate the host's horizontal quadtree or near meshes.
    pub fn needs_vertical_source(&self) -> bool {
        self.vertical.as_ref().is_some_and(|v| {
            !v.source.current()
                && v.worker
                    .as_ref()
                    .and_then(|w| w.handle.as_ref())
                    .is_none_or(thread::JoinHandle::is_finished)
        })
    }

    pub fn replace_vertical_source(&mut self, renderer: &mut Renderer, source: VerticalSource) {
        if let Some(v) = self.vertical.as_mut() {
            v.revoke(renderer);
            **v = Vertical::new(v.shape, source, v.context.clone());
            v.previous = self.shared.previous.clone();
        }
    }

    pub fn update_vertical(
        &mut self,
        renderer: &mut Renderer,
        camera: [f64; 3],
        distance: u32,
        private: bool,
        aim: Option<Focus>,
    ) {
        let Some(outer) = self.vertical.as_mut() else {
            return;
        };
        if outer.source.current() {
            outer.replan(
                View::new(camera, distance, self.reduced_detail),
                aim,
                renderer,
            );
            let ok = outer.advance(
                renderer,
                self.shared.looks.load(Ordering::Relaxed),
                self.shared.shader_pack.load(Ordering::Relaxed),
                self.shared.leaf_faces.load(Ordering::Relaxed),
                self.shared.smooth_lighting.load(Ordering::Relaxed),
                self.shared.biome_blend.load(Ordering::Relaxed),
                self.near_loading,
            );
            if outer.source.current() {
                if !ok {
                    renderer.clear_vertical_lods();
                    self.vertical = None;
                }
                return;
            }
        }
        // During a private crossing the position packet can lag the server
        // by a frame. Freeze the last GPU image for shift_far_scene, but
        // stop its worker immediately and never accept another reply.
        if private {
            outer.stop();
        } else {
            outer.revoke(renderer);
        }
    }

    /// Fully resident refined footprints and the number currently desired.
    pub fn vertical_focus(&self) -> (usize, usize) {
        self.vertical.as_ref().map_or((0, 0), |v| {
            let ready = v
                .sharpen
                .iter()
                .filter(|(piece, splits)| v.refined.get(*piece) == Some(*splits))
                .count();
            (ready, v.sharpen.len())
        })
    }

    /// X/Z footprints for a single publication pass. Overlapping bands
    /// and the main window form one decision even when their LOD differs.
    pub(crate) fn window_targets(&self) -> Option<Vec<(TileKey, bool)>> {
        if self.cutout_pending.is_some() || self.reselect || self.plan.nodes.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(self.plan.nodes.len());
        for &key in self.plan.nodes.iter() {
            if !self.plan.split.contains(&key) {
                // A complete near column intentionally has no far mesh.
                // It counts once its cutout is published. A retiring
                // column may still be an empty stand-in waiting for its
                // observed summary, even though it remains in "covered".
                let near = key.level == 0 && self.full.contains(&(key.x, key.z));
                out.push((
                    key,
                    self.ready.contains_key(&key) && (near || self.active.contains(&key)),
                ));
            }
        }
        out.extend(self.unmeshed.iter().map(|&key| (key, false)));
        if let Some(v) = &self.vertical {
            if !v.source.current() {
                return None;
            }
            out.extend(
                v.wanted
                    .iter()
                    .map(|piece| (piece.key, v.loaded.contains(piece))),
            );
        }
        Some(out)
    }

    /// Target tiles, finished (including empty), pending and failed.
    pub fn vertical_progress(&self) -> Option<(usize, usize, usize, usize)> {
        self.vertical.as_ref().map(|v| {
            (
                v.wanted.len(),
                v.loaded.len(),
                v.pending.len(),
                v.failed.len(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lod::Span;
    use horizon_world::registry::BlockStateId;

    const SHAPE: LevelShape = LevelShape {
        min_y: -192,
        height: 640,
        logical_height: 640,
        ..LevelShape::OVERWORLD
    };

    #[test]
    fn maxless_vertical_publication_counts_near_coverage_only_until_it_retires() {
        let mut lod = Lod::scheduler_for_test();
        let near = TileKey {
            x: -3,
            z: 7,
            level: 0,
        };
        let missing = TileKey { x: -4, ..near };
        let column = (near.x, near.z);
        Arc::make_mut(&mut lod.plan.nodes).extend([near, missing]);
        lod.reselect = false;
        lod.cover(Some([column].into_iter().collect()));
        assert!(!lod.active.contains(&near));
        assert!(lod.window_targets().is_none(), "cutout still pending");
        lod.publish_cutout_if_ready();
        assert!(lod.take_cutout().unwrap().contains(&column));
        let settled = lod.window_targets().unwrap();
        assert!(settled.contains(&(near, true)));
        assert!(settled.contains(&(missing, false)));

        lod.cover(Some(Default::default()));
        assert!(lod.covered.contains(&column) && lod.retiring.contains(&column));
        assert!(lod.window_targets().unwrap().contains(&(near, false)));
        lod.cover(Some([column].into_iter().collect()));
        assert!(lod.window_targets().unwrap().contains(&(near, true)));
    }

    #[test]
    fn maxless_vertical_readers_cannot_pin_or_reuse_a_revoked_view() {
        let mut scope = Arc::new(());
        let source = VerticalSource::new(
            &scope,
            SHAPE,
            |dy| if dy == -640 { 0..0 } else { -192..448 },
            |_, _| None,
        );
        let worker = source.clone();
        assert!(source.band(-640).is_none());
        assert!(worker.band(-1280).is_some());
        assert!(worker.band(0).is_none());
        scope = Arc::new(());
        let fresh = VerticalSource::new(&scope, SHAPE, |_| -192..448, |_, _| None);
        assert!(!source.current());
        assert!(worker.band(-1280).is_none());
        assert!(fresh.band(-640).is_some());
    }

    #[test]
    fn maxless_clipped_view_plans_against_the_first_readable_row() {
        let scope = Arc::new(());
        let source = VerticalSource::new(
            &scope,
            SHAPE,
            |dy| if dy == 640 { 128..448 } else { 0..0 },
            |_, _| None,
        );
        let visible =
            |distance| View::new([0., 128., 0.], distance, false).plan(SHAPE, &source.bands);
        // Upper edge of the camera cell is 160, the band starts at 768.
        assert!(visible(38).is_empty());
        assert!(!visible(39).is_empty());
        assert!(visible(64).iter().all(|p| p.dy == 640));
    }

    #[test]
    fn failed_band_reopens_on_the_next_plan_and_keeps_its_reader() {
        use crate::lod::Surface;

        struct Platform(Surface);
        impl LodSampler for Platform {
            fn sample(&mut self, _: i32, _: i32) -> Option<Surface> {
                Some(self.0)
            }
        }

        let deck = Surface {
            height: 120,
            state: BlockStateId(7),
            water: None,
            biome: 0,
        };
        let mut bands = BandSamplers::default();
        let mut opens = 0;
        let mut read = |plan, x| {
            bands
                .get(plan, -640, || {
                    opens += 1;
                    (opens > 1).then(|| Box::new(Platform(deck)) as Box<dyn LodSampler>)
                })
                .and_then(|sampler| sampler.sample(x, 0))
        };
        assert_eq!(read(1, 0), None);
        assert_eq!(read(1, 64), None);
        assert_eq!(read(2, 64), Some(deck));
        assert_eq!(read(3, 0), Some(deck));
        assert_eq!(opens, 2);
    }

    #[test]
    fn maxless_vertical_plans_cover_near_and_far_positions_once_in_both_directions() {
        let at = [-70., 128., 3.];
        let full = bands(SHAPE, |_| -192..448);
        assert!(View::new(at, 12, false).plan(SHAPE, &full).is_empty());
        for reduced in [false, true] {
            for distance in [16, 24, 32, 33, 40, 64, 1024] {
                for y in [-191, 32, 223, 447] {
                    let view = View::new([at[0], y as f64, at[2]], distance, reduced);
                    let plan = view.plan(SHAPE, &full);
                    let actual: FxHashSet<_> = plan.iter().copied().collect();
                    assert_eq!(actual.len(), plan.len());
                    assert!(plan.len() <= 502);
                    assert!(
                        plan.iter()
                            .all(|p| p.dy != 0 && (2..=4).contains(&p.key.level))
                    );
                    for delta in [-1023_i32, -841, -391, -226, 226, 391, 841, 1023] {
                        let block = y + delta;
                        let dy = (block - SHAPE.min_y).div_euclid(SHAPE.height) * SHAPE.height;
                        if dy == 0 || delta.abs() >= view.radius {
                            continue;
                        }
                        let matches = plan
                            .iter()
                            .filter(|p| {
                                let [x, _, z] = p.key.origin();
                                p.dy == dy
                                    && (x..x + p.key.size()).contains(&-70)
                                    && (z..z + p.key.size()).contains(&3)
                            })
                            .count();
                        assert_eq!(matches, 1, "{view:?} at {block}");
                    }
                }
            }
        }
        assert_eq!(View::new(at, 64, false), View::new(at, u32::MAX, false));
    }

    #[test]
    fn maxless_tight_tile_bound_over_all_camera_phases() {
        // The count is monotone between resolution changes. Test each
        // regime at its maximum radius. The widest tiling repeats every
        // 256 blocks, the camera cell every 64 horizontally and 32 upward.
        let mut biggest = 0;
        let full = bands(SHAPE, |_| -192..448);
        for (distance, reduced) in [(32, false), (64, false), (64, true)] {
            for x in (0..256).step_by(64) {
                for z in (0..256).step_by(64) {
                    for y in (SHAPE.min_y..SHAPE.max_y()).step_by(32) {
                        let camera = [x as f64, y as f64, z as f64];
                        let n = View::new(camera, distance, reduced)
                            .plan(SHAPE, &full)
                            .len();
                        biggest = biggest.max(n);
                    }
                }
            }
        }
        assert_eq!(biggest, 502);
    }

    #[test]
    fn maxless_vertical_tile_edge_and_reduction_keep_both_layers() {
        let span = |y| Span {
            min: y,
            max: y + 1,
            state: BlockStateId(1),
            biome: 0,
            light: 240,
        };
        let columns = std::array::from_fn(|i| {
            let mut column = Column::default();
            if i % CELLS >= 8 {
                column.spans.push(span(-183));
                column.spans.push(span(433));
            }
            column
        });
        for width in [2, 4, 8] {
            let reduced = coarser(&columns, width);
            for (before, after) in columns.iter().zip(reduced) {
                assert_eq!(before.spans, after.spans);
            }
        }
    }

    #[test]
    fn zoom_above_and_below_tracks_each_viewport_and_respects_reduced_detail() {
        let view = View::new([0.5, 128., 0.5], 64, false);
        let bands = bands(SHAPE, |_| -192..448);
        let plan = view.plan(SHAPE, &bands);
        for pitch in [-90., 90.] {
            let aim = Focus::new(20., pitch, 8., [1920, 1080]).unwrap();
            let targets = refinement_set(view, Some(aim), &plan, &bands, &Detail::default());
            assert!(!targets.is_empty() && targets.len() <= MAX_SPLITS);
            assert!(targets.values().any(|s| s.0.count_ones() > 1));
            let extra: usize = targets
                .iter()
                .map(|(p, &s)| p.parts(s, None).len() - 1)
                .sum();
            assert!(extra <= 3 * MAX_SPLITS);
            assert!(
                targets
                    .keys()
                    .all(|p| if pitch < 0. { p.dy > 0 } else { p.dy < 0 })
            );
            assert!(
                refinement_set(
                    View {
                        reduced: true,
                        ..view
                    },
                    Some(aim),
                    &plan,
                    &bands,
                    &targets
                )
                .is_empty()
            );
            assert!(refinement_set(view, None, &plan, &bands, &targets).is_empty());
            assert_eq!(
                targets,
                refinement_set(view, Some(aim), &plan, &bands, &targets)
            );
            let small = Focus::new(20., pitch, 8., [960, 540]).unwrap();
            assert!(small.focal_px < aim.focal_px);
        }
        // Looking up normally must also shape the adjacent bands. No
        // spyglass or mod is required to approach an island's underside.
        let normal = Focus::new(0., -90., 70., [1920, 1080]).unwrap();
        let upward = refinement_set(view, Some(normal), &plan, &bands, &Detail::default());
        assert!(!upward.is_empty() && upward.keys().all(|p| p.dy > 0));
        assert!(upward.values().all(|&s| s == Splits::FIRST));
        assert!(Focus::new(0., 0., f32::NAN, [600, 800]).is_none());
        assert!(Focus::new(0., 0., 10., [600, 0]).is_none());
    }

    #[test]
    fn maxless_vertical_wide_fall_resolves_the_aim_across_both_lower_decks() {
        // Global Y 5,000,000,000 in the 4,999,999,872 window. The projection
        // uses local coordinates even after a large transfer or rebase.
        let eye = [0.5, 128., 0.5];
        let view = View::new(eye, 16384, false);
        let bands = bands(SHAPE, |_| -192..448);
        let plan = view.plan(SHAPE, &bands);
        for pitch in [80., 90.] {
            let aim = Focus::new(0., pitch, 110., [1280, 720])
                .unwrap()
                .from_eye(eye);
            let targets = refinement_set(view, Some(aim), &plan, &bands, &Detail::default());
            let leaves: Vec<_> = targets
                .iter()
                .flat_map(|(p, &s)| p.parts(s, None))
                .collect();
            assert!(leaves.len() <= targets.len() + 3 * DOWN_SPLITS);
            assert!(targets.keys().all(|p| p.dy < 0));
            assert_eq!(
                targets,
                refinement_set(view, Some(aim), &plan, &bands, &targets)
            );
            // Intersect the line of sight with the upper edge of each
            // band. Preserve all four touching cells at the tile junction.
            for (dy, gap, level) in [(-640, 320., 0), (-1280, 960., 2)] {
                let along = (gap * (90.0 - pitch).to_radians().tan()).round() as i32;
                for x in [-1, 0] {
                    for z in [along - 1, along] {
                        let at_aim: Vec<_> = leaves
                            .iter()
                            .filter(|p| {
                                let [ox, _, oz] = p.key.origin();
                                p.dy == dy
                                    && (ox..ox + p.key.size()).contains(&x)
                                    && (oz..oz + p.key.size()).contains(&z)
                            })
                            .collect();
                        assert_eq!(at_aim.len(), 1, "{pitch} at {x} {dy} {z}");
                        assert!(at_aim[0].key.level <= level, "{pitch} at {x} {dy} {z}");
                    }
                }
            }
        }
    }

    #[test]
    fn maxless_vertical_descent_keeps_both_river_banks_in_detail() {
        // Y 474, origin 384. Through the first row of islands the
        // mainland at Y 63 is visible across the width of a wide view.
        let eye = [0.5, 90., 0.5];
        let view = View::new(eye, 16384, false);
        let bands = bands(SHAPE, |_| -192..448);
        let plan = view.plan(SHAPE, &bands);
        let aim = Focus::new(0., 68., 110., [1280, 720])
            .unwrap()
            .from_eye(eye);
        let detail = refinement_set(view, Some(aim), &plan, &bands, &Detail::default());
        for x in -4..4 {
            for z in -1..3 {
                let p = Piece {
                    key: TileKey { x, z, level: 3 },
                    dy: -640,
                };
                assert!(detail.contains_key(&p), "coarse bank at {x}, {z}");
            }
        }
        assert_eq!(
            detail,
            refinement_set(view, Some(aim), &plan, &bands, &detail)
        );
    }

    #[test]
    fn maxless_vertical_zoom_follows_the_eye_inside_one_coverage_cell() {
        let left = [0.5, 128., 0.5];
        let right = [62., 128., 62.];
        let view = View::new(left, 32, false);
        assert_eq!(view, View::new(right, 32, false));
        let bands = bands(SHAPE, |_| -192..448);
        let plan = view.plan(SHAPE, &bands);
        let aim = Focus::new(0., -90., 7., [1920, 1080]).unwrap();
        let at = |eye| {
            refinement_set(
                view,
                Some(aim.from_eye(eye)),
                &plan,
                &bands,
                &Detail::default(),
            )
        };
        assert_eq!(at(left), at([0.7, 128.2, 0.7]));
        let west = at(left);
        let east = at(right);
        assert!(west.keys().any(|p| p.key.x < 0 && p.key.z < 0));
        assert!(east.keys().any(|p| p.key.x > 0 && p.key.z > 0));
        assert_ne!(west, east);
    }

    #[test]
    fn vertical_children_zoom_can_resolve_all_four_corners_below_a_deck() {
        let eye = [0.5, 128., 0.5];
        let view = View::new(eye, 40, false);
        let bands = bands(SHAPE, |_| -192..448);
        let plan = view.plan(SHAPE, &bands);
        let aim = Focus::new(0., -90., 7., [1920, 1080])
            .unwrap()
            .from_eye(eye);
        let detail = refinement_set(view, Some(aim), &plan, &bands, &Detail::default());
        let leaves: Vec<_> = detail.iter().flat_map(|(p, &s)| p.parts(s, None)).collect();
        assert!(leaves.len() <= detail.len() + 3 * MAX_SPLITS);
        for x in [-1, 0] {
            for z in [-1, 0] {
                assert!(leaves.contains(&Piece {
                    key: TileKey { x, z, level: 0 },
                    dy: 640
                }));
            }
        }
    }

    #[test]
    fn vertical_children_keep_common_leaves_on_a_turn_or_zoom_release() {
        let root = Piece {
            key: TileKey {
                x: -1,
                z: 0,
                level: 4,
            },
            dy: 1280,
        };
        // Two siblings in focus, then one changes. Include a path
        // through the last internal node of a level-four tree.
        let deep = Splits(1 | 1 << 4 | 1 << 20 | 1 << 84);
        let views = [
            Splits::BASE,
            Splits::FIRST,
            Splits(0b1011),
            Splits(0b0111),
            deep,
        ];
        for from in views {
            for to in views {
                let mut live: FxHashSet<_> = root.parts(from, None).into_iter().collect();
                let expected: FxHashSet<_> = root.parts(to, None).into_iter().collect();
                for new in root.parts(to, Some(from)) {
                    assert!(live.insert(new), "rebuilding an unchanged sibling");
                }
                for old in root.parts(from, Some(to)) {
                    assert!(!expected.contains(&old));
                    assert!(live.remove(&old));
                }
                assert_eq!(live, expected);
            }
        }
    }

    #[test]
    fn maxless_vertical_dense_refinement_never_needs_a_larger_atomic_upload() {
        let root = Piece {
            key: TileKey {
                x: -1,
                z: 0,
                level: 4,
            },
            dy: -1280,
        };
        let mut prior = Splits::BASE;
        for target in [
            Splits((1 << 21) - 1),
            Splits(1 | 1 << 4 | 1 << 20 | 1 << 84),
            Splits(1 | 1 << 1 | 1 << 5 | 1 << 21),
            Splits::FIRST,
            Splits::BASE,
        ] {
            let mut live: FxHashSet<_> = root.parts(prior, None).into_iter().collect();
            while prior != target {
                let next = prior.toward(target);
                assert!((next.0 ^ target.0).count_ones() < (prior.0 ^ target.0).count_ones());
                let added = root.parts(next, Some(prior));
                assert!(added.len() * MAX_QUADS <= MAX_GROUP_QUADS);
                for part in added {
                    assert!(live.insert(part));
                }
                for part in root.parts(prior, Some(next)) {
                    assert!(live.remove(&part));
                }
                assert_eq!(live, root.parts(next, None).into_iter().collect());
                prior = next;
            }
        }
    }

    #[test]
    fn vertical_children_cover_the_original_footprint_once_even_for_negative_tiles() {
        for level in 2..=4 {
            let p = Piece {
                key: TileKey { x: -9, z: 4, level },
                dy: -640,
            };
            let [x, _, z] = p.key.origin();
            for splits in [Splits::FIRST, Splits(0b11111), Splits(0b10101)] {
                let children = p.parts(splits, None);
                assert_eq!(children.len(), 1 + 3 * splits.0.count_ones() as usize);
                for dx in 0..p.key.size() {
                    for dz in 0..p.key.size() {
                        assert_eq!(
                            children
                                .iter()
                                .filter(|c| {
                                    let [cx, _, cz] = c.key.origin();
                                    c.dy == p.dy
                                        && (cx..cx + c.key.size()).contains(&(x + dx))
                                        && (cz..cz + c.key.size()).contains(&(z + dz))
                                })
                                .count(),
                            1
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn maxless_stages_small_pieces_without_a_frame_roundtrip_and_returns_space_on_drop() {
        let (mut stage, tx) = Staging::new();
        // An entire burst of small meshes fits before the first frame.
        for _ in 0..AHEAD {
            assert_eq!(stage.charge(128), Some(()));
        }
        let charged = AHEAD * 128;
        assert_eq!(stage.free, MAX_STAGED_QUADS - charged);
        // A completed four-child refinement still fits beside the base
        // wave. No frame or refund has happened yet.
        assert_eq!(stage.charge(4 * 512), Some(()));
        assert_eq!(stage.free, MAX_STAGED_QUADS - charged - 2048);
        // A full focused replacement can finish behind a wave of small
        // replies. Its own size bound stays independent of queue space.
        assert_eq!(stage.charge(MAX_GROUP_QUADS), Some(()));
        drop(Refund(&tx, 2048));
        for _ in 0..AHEAD {
            drop(Refund(&tx, 128));
        }
        drop(tx);
        // The next full group needs every refund from the small replies.
        assert_eq!(stage.charge(MAX_GROUP_QUADS), Some(()));
        assert_eq!(stage.free, 0);
        // Stop wakes a blocked producer, even if nothing else was uploaded.
        assert_eq!(stage.charge(1), None);
    }

    #[test]
    fn a_long_climb_admits_coverage_and_reserves_a_turn_for_the_oldest_visible_job() {
        let p = |x| Piece {
            key: TileKey { x, z: 2, level: 2 },
            dy: 640,
        };
        let loaded: FxHashSet<_> = [p(0)].into_iter().collect();
        let mut queue: VecDeque<_> = (0..5).map(p).collect();
        let mut priority: Vec<_> = (0..5).map(p).collect();
        assert!(job_limit(true) > 0 && job_limit(true) < job_limit(false));
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 0, 0),
            Some(p(4))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 0, 3),
            Some(p(1))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 0, 4),
            Some(p(3))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 0, 5),
            Some(p(2))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 0, 6),
            Some(p(0))
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn maxless_focus_recovers_its_turn_while_peripheral_tiles_keep_progressing() {
        let p = |x| Piece {
            key: TileKey { x, z: 0, level: 2 },
            dy: -640,
        };
        let loaded = [p(0)].into_iter().collect();
        let mut queue = VecDeque::from([p(1), p(2), p(3), p(0)]);
        let mut priority = vec![p(1), p(2), p(3), p(0)];
        // A full refinement queue must neither block the base work nor
        // discard the focus request. Every fourth turn is still FIFO.
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, false, NEAR_AHEAD, 2),
            Some(p(3))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, false, 0, 3),
            Some(p(1))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, false, 0, 4),
            Some(p(0))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, false, 0, 5),
            Some(p(2))
        );
        let mut queue = VecDeque::from([p(1), p(2), p(3), p(0)]);
        let mut priority = vec![p(1), p(2), p(3), p(0)];
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 0, 1),
            Some(p(3))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 0, 2),
            Some(p(0))
        );
        assert_eq!(
            take_next(&mut queue, &mut priority, &loaded, true, 1, 3),
            Some(p(1))
        );
    }
}
