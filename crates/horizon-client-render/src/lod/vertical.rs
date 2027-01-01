//! Optional views above and below a sliding simulation window. These tiles
//! remain separate from the horizontal quadtree: a near column covers only
//! the central 640 blocks and an observed chunk can replace only that part.
//! Each job samples one horizontal tile and any bordering liquid contacts
//! from a read-only neighboring slice.
mod shore;

use super::{
    CELLS, Column, FxHashMap, FxHashSet, Lod, LodSampler, LodSource, SectionMesh, TileKey,
    WorkerContext, mesh,
};
use crate::{chunk::LevelShape, gfx::Renderer};
use std::{
    collections::VecDeque,
    ops::Range,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Static natural terrain behind the meshes. The simulation sends only a
/// signed local height and the same seed it uses to generate each belt.
pub struct IslandView {
    pub(crate) spacing: i32,
    pub(crate) zero: i32,
    pub(crate) ceiling: i32,
    pub(crate) layers: Vec<[u32; 4]>,
}

impl IslandView {
    pub fn new(
        mainland: Option<(i32, u64)>,
        spacing: i32,
        zero: i32,
        ceiling: i32,
        layers: impl Iterator<Item = (i32, u64, bool)>,
    ) -> Self {
        let ground =
            mainland.map(|(y, seed)| [seed as u32, (seed >> 32) as u32, y as u32, 1 << 17]);
        let islands = layers.map(|(height, hash, first)| {
            // Precompute both irregular 160-block placement offsets here.
            // Hash words are little-endian, local heights stay signed.
            let offsets =
                (hash % 160) as u32 | (((hash >> 24) % 160) as u32) << 8 | u32::from(first) << 16;
            [hash as u32, (hash >> 32) as u32, height as u32, offsets]
        });
        let layers = ground.into_iter().chain(islands).collect();
        Self {
            spacing,
            zero,
            ceiling,
            layers,
        }
    }
}

/// The simulation grants a view of specific offsets until a change of writers.
/// Readers and queued replies never keep that grant alive. Only the worker
/// opens a band. Global heights stay out of the renderer and its cache keys.
#[derive(Clone)]
pub struct VerticalSource {
    scope: Weak<()>,
    bands: Vec<Band>,
    open: Arc<OpenBand>,
    islands: Option<Arc<dyn Fn(u32) -> IslandView + Send + Sync>>,
}

type OpenBand = dyn Fn(i32, Range<i32>) -> Option<Arc<dyn LodSource>> + Send + Sync;

#[derive(Clone)]
struct Band {
    dy: i32,
    visible: Range<i32>,
    cuts: mesh::CutPlanes,
    surface: bool,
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
                surface: false,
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
            islands: None,
        }
    }

    /// Mark the native surface before sampling. Keep the same resolution
    /// across each band so moving sideways never exposes a missing child
    /// or mismatched water edge while a finer mesh is still in flight.
    pub fn with_surface(mut self, surface: Range<i32>) -> Self {
        for band in &mut self.bands {
            band.surface = !surface.is_empty()
                && band.visible.start + band.dy < surface.end
                && surface.start < band.visible.end + band.dy;
        }
        self
    }

    pub fn with_islands(
        mut self,
        make: impl Fn(u32) -> IslandView + Send + Sync + 'static,
    ) -> Self {
        self.islands = Some(Arc::new(make));
        self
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

const AHEAD: usize = 4;
// A fast descent can leave fewer than 50 display frames to replace nearly
// 500 adjacent tiles. Keep the same worker and per-frame upload budget.
const HANDOFF_AHEAD: usize = 16;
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
    flight: bool,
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
            flight: false,
        }
    }

    /// A private flight can cross several slabs before the new view has
    /// arrived. Fill a swept volume in both directions. Keep it fixed in
    /// this frame so reversing, hovering and turning do not evict its edges.
    fn flight(mut self, shape: LevelShape) -> Self {
        if self.radius >= 256 && (shape.min_y..shape.max_y()).contains(&self.at[1]) {
            self.at[1] = shape.min_y + shape.height / 2;
            self.flight = true;
        }
        self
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
            let distance_y = self.gap(1, range.start + dy, range.end - range.start);
            // Pre-render up to one window of travel, without increasing
            // horizontal distance or touching a band outside the grant.
            let lead = if self.flight {
                i64::from(shape.height)
            } else {
                0
            };
            let yy = (distance_y - lead).max(0).pow(2);
            if yy >= rr {
                continue;
            }
            // Four blocks is the widest grid the canopy sampler can draw.
            // A boundary can split the canopy from the ground beneath it.
            // Keep both sides on the same world-aligned grid even when the
            // surface is entirely in the second band.
            let second = dy.abs() == 2 * shape.height;
            let level = if self.flight && !self.reduced && band.surface {
                2
            } else if second || self.reduced {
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
                            dd - yy + distance_y.pow(2),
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

enum Job {
    Tile(Request),
    Islands(u32, Box<dyn FnOnce(IslandView) + Send>),
}

struct Request {
    piece: Piece,
    plan: u64,
    looks: u8,
    shader_pack: bool,
}

struct ResultTile {
    piece: Piece,
    plan: u64,
    mesh: Option<SectionMesh>,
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

/// Retire the channel before joining. A worker is never more than one
/// in-progress grid away from stopping, even after a large teleport.
struct Worker {
    jobs: Option<mpsc::SyncSender<Job>>,
    finished: mpsc::Receiver<ResultTile>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Worker {
    fn start(source: VerticalSource, context: Arc<WorkerContext>) -> std::io::Result<Self> {
        // At most one extra request for the distant, view-independent rows.
        let (tx, rx) = mpsc::sync_channel::<Job>(HANDOFF_AHEAD + 1);
        let (done, finished) = mpsc::channel();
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
                        Ok(Job::Tile(job)) => job,
                        Ok(Job::Islands(chunks, reply)) => {
                            if source.current()
                                && let Some(build) = &source.islands
                            {
                                let view = build(chunks);
                                if source.current() {
                                    reply(view);
                                }
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            horizon_threads::release_if_asked();
                            continue;
                        }
                    };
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
                    let mesh = sampler.and_then(|sampler| {
                        shore
                            .build(piece, sampler, &liquids, &quit, |columns, edges| {
                                let refs: [&[super::Span]; CELLS * CELLS] =
                                    std::array::from_fn(|i| columns[i].spans.as_slice());
                                let mesh = mesher.mesh(
                                    piece.key,
                                    &refs,
                                    &FxHashSet::default(),
                                    None,
                                    &context,
                                    edges,
                                    &[],
                                );
                                ((mesh.solid.len() + mesh.translucent.len()) / 4 <= MAX_QUADS)
                                    .then_some(mesh)
                            })
                            .map(|mut mesh| {
                                mesh.sort_solid_for_lod();
                                super::packed::lay_out(&mut mesh);
                                mesh
                            })
                    });
                    let result = ResultTile {
                        piece,
                        plan: request.plan,
                        mesh,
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
            stop,
            handle: Some(handle),
        })
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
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
    shape: LevelShape,
    source: VerticalSource,
    context: Arc<WorkerContext>,
    worker: Option<Worker>,
    view: Option<View>,
    plan: u64,
    wanted: FxHashSet<Piece>,
    loaded: FxHashSet<Piece>,
    failed: FxHashSet<Piece>,
    retry_at: Option<Instant>,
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
            worker: None,
            view: None,
            plan: 0,
            wanted: FxHashSet::default(),
            loaded: FxHashSet::default(),
            failed: FxHashSet::default(),
            retry_at: None,
            queue: VecDeque::new(),
            pending: FxHashSet::default(),
        }
    }

    fn replan(&mut self, view: View, renderer: &mut Renderer) {
        if self.view == Some(view) {
            return;
        }
        self.view = Some(view);
        self.plan = self.plan.wrapping_add(1);
        let plan = view.plan(self.shape, &self.source.bands);
        self.wanted = plan.iter().copied().collect();
        self.loaded.retain(|piece| {
            if self.wanted.contains(piece) {
                return true;
            }
            renderer.remove_vertical_lod(piece.key, piece.dy);
            false
        });
        self.failed.clear();
        self.retry_at = None;
        self.queue = plan
            .into_iter()
            .filter(|p| !self.pending.contains(p) && !self.loaded.contains(p))
            .collect();
    }

    fn advance(
        &mut self,
        renderer: &mut Renderer,
        looks: u8,
        shader_pack: bool,
        loading: bool,
        distance: Option<u32>,
    ) -> bool {
        // A flight plan can stay fixed for an entire climb. A transient
        // read or upload failure must not permanently strand the handoff.
        if self.retry_at.is_some_and(|when| Instant::now() >= when) && !loading {
            // BandSamplers caches a failed reader for one plan.
            self.plan = self.plan.wrapping_add(1);
            self.queue.extend(self.failed.drain());
            self.retry_at = None;
        }
        if self.worker.is_none() {
            if self.queue.is_empty() || loading {
                return true;
            }
            self.worker = match Worker::start(self.source.clone(), self.context.clone()) {
                Ok(worker) => Some(worker),
                Err(e) => {
                    log::warn!("Cannot start vertical terrain worker: {e}");
                    return false;
                }
            };
        }
        let worker = self.worker.as_ref().unwrap();
        if let Some(chunks) = distance
            && let Some(task) = renderer.prepare_distant_islands(chunks)
            && worker
                .jobs
                .as_ref()
                .unwrap()
                .try_send(Job::Islands(chunks, task))
                .is_err()
        {
            return false;
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1) {
            let ResultTile { piece, plan, mesh } = match worker.finished.try_recv() {
                Ok(item) => item,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            };
            self.pending.remove(&piece);
            if !self.wanted.contains(&piece) || !self.source.current() {
                continue;
            }
            if let Some(mesh) = mesh
                && renderer.try_upload_vertical_lod(piece.key, piece.dy, &mesh)
            {
                self.loaded.insert(piece);
            } else if plan != self.plan {
                // This piece was pending when we replanned, so the new queue
                // skipped it. Give it the same retry as other failed tiles.
                self.queue.push_back(piece);
            } else {
                // Never guess coverage for a failed read or a rejected
                // mesh. Empty but valid grids do count as loaded.
                self.failed.insert(piece);
                if self.view.is_some_and(|view| view.flight) {
                    self.retry_at
                        .get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
                }
            }
        }
        // A job stays pending through sampling, meshing AND the reply queue.
        // The bound holds even when the render thread stalls or turns away.
        let limit = if self.view.is_some_and(|view| view.flight) || renderer.lod_handoff().is_some()
        {
            HANDOFF_AHEAD
        } else {
            AHEAD
        };
        while !loading && self.pending.len() < limit {
            let Some(piece) = self.queue.pop_front() else {
                break;
            };
            let request = Request {
                piece,
                plan: self.plan,
                looks,
                shader_pack,
            };
            if worker
                .jobs
                .as_ref()
                .unwrap()
                .try_send(Job::Tile(request))
                .is_err()
            {
                return false;
            }
            self.pending.insert(piece);
        }
        true
    }

    fn revoke(&mut self, renderer: &mut Renderer) {
        if self.view.take().is_some() {
            self.stop();
            self.wanted.clear();
            self.loaded.clear();
            self.failed.clear();
            self.retry_at = None;
            self.pending.clear();
            self.queue.clear();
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
        }
    }

    pub fn update_vertical(
        &mut self,
        renderer: &mut Renderer,
        camera: [f64; 3],
        distance: u32,
        private: bool,
    ) {
        let Some(outer) = self.vertical.as_mut() else {
            return;
        };
        let islands = private && distance > MAX_CHUNKS && outer.source.islands.is_some();
        if !islands {
            renderer.clear_distant_islands();
        }
        if outer.source.current() {
            let mut view = View::new(camera, distance, self.reduced_detail);
            if private {
                view = view.flight(outer.shape);
            }
            outer.replan(view, renderer);
            // Repeated crossings can keep near terrain loading for the
            // whole flight. Start the single worker before the first one.
            let wait = self.near_loading
                && !(private && (!self.small || renderer.lod_handoff().is_some()));
            let ok = outer.advance(
                renderer,
                self.shared.looks.load(Ordering::Relaxed),
                self.shared.shader_pack.load(Ordering::Relaxed),
                wait,
                islands.then_some(distance),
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
    fn maxless_flight_prepares_both_directions_without_churning_at_altitude_edges() {
        let bands = bands(SHAPE, |_| -192..448);
        let mut largest = 0;
        for (distance, reduced) in [
            (16, false),
            (32, false),
            (33, false),
            (64, false),
            (32768, true),
        ] {
            for x in (0..256).step_by(64) {
                for z in (0..256).step_by(64) {
                    let view =
                        |y: i32| View::new([x as f64, y as f64, z as f64], distance, reduced);
                    let flight = view(128).flight(SHAPE);
                    assert_eq!(flight, view(32).flight(SHAPE));
                    assert_eq!(flight, view(223).flight(SHAPE));
                    let plan = flight.plan(SHAPE, &bands);
                    largest = largest.max(plan.len());
                    let ready: FxHashSet<_> = plan.iter().copied().collect();
                    assert_eq!(ready.len(), plan.len());
                    for y in [32, 223, 32 - 512, 223 + 512] {
                        assert!(
                            view(y)
                                .plan(SHAPE, &bands)
                                .iter()
                                .all(|p| ready.contains(p))
                        );
                    }
                }
            }
        }
        // The radius is monotone within each resolution regime. Testing
        // the maximum at each resolution covers every camera-cell phase.
        assert_eq!(largest, 630);
    }

    #[test]
    fn maxless_mainland_keeps_the_canopy_grid_above_and_below_the_window() {
        let scope = Arc::new(());
        let ordinary = bands(SHAPE, |_| -192..448);
        let mut largest = 0;
        // Straddle both donor bands on each side, including every horizontal
        // camera-cell phase. A mainland is much narrower than the live window.
        for (cut, direction) in [(-832, -1), (1088, 1)] {
            let source = VerticalSource::new(&scope, SHAPE, |_| -192..448, |_, _| None)
                .with_surface(cut - 64..cut + 137);
            for x in (0..256).step_by(64) {
                for z in (0..256).step_by(64) {
                    let view = View::new([x as f64, 32., z as f64], 64, false);
                    assert_eq!(view.plan(SHAPE, &source.bands), view.plan(SHAPE, &ordinary));
                    let plan = view.flight(SHAPE).plan(SHAPE, &source.bands);
                    largest = largest.max(plan.len());
                    for band in &source.bands {
                        let levels: FxHashSet<_> = plan
                            .iter()
                            .filter(|p| p.dy == band.dy)
                            .map(|p| p.key.level)
                            .collect();
                        let expected = match band.dy * direction {
                            640 | 1280 => 2,
                            -640 => 3,
                            -1280 => 4,
                            _ => unreachable!(),
                        };
                        assert_eq!(levels.len(), 1);
                        assert!(levels.contains(&expected));
                    }
                }
            }
        }
        assert_eq!(largest, 2112);
        let source =
            VerticalSource::new(&scope, SHAPE, |_| -192..448, |_, _| None).with_surface(-192..448);
        let full = View::new([0., 223., 0.], 64, false).flight(SHAPE);
        assert_eq!(full.plan(SHAPE, &source.bands), full.plan(SHAPE, &ordinary));
        // A further stride can put the whole forest in the outer band.
        // Follow one real column through the crossing, including negative X.
        let tree = |origin: i32| {
            let source = VerticalSource::new(&scope, SHAPE, |_| -192..448, |_, _| None)
                .with_surface(-origin..201 - origin);
            full.plan(SHAPE, &source.bands)
                .into_iter()
                .find(|p| {
                    let [x, _, z] = p.key.origin();
                    let w = p.key.size();
                    (x..x + w).contains(&-3)
                        && (z..z + w).contains(&17)
                        && (-192..448).contains(&(90 - origin - p.dy))
                })
                .unwrap()
        };
        let a = tree(896);
        let b = tree(1024);
        let c = tree(1152);
        assert_eq!([a.dy, b.dy, c.dy], [-640, -1280, -1280]);
        assert_eq!(a.key.level, 2);
        assert_eq!(a.key, b.key);
        assert_eq!(a.key, c.key);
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
}
