//! Propagate edits between disjoint Maxless simulation windows whose sky
//! belongs to the same belt. A receiver needs one ray per X/Z lane, through
//! the sections between its top and its own next daylight plane.
use super::{Dim, Game, SaveDir, Streaming, World};
use horizon_client::{
    Result,
    maxless::{SHAPE, Window},
};
#[path = "frame_sky/worker.rs"]
mod worker;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Weak, mpsc},
};
use worker::{Request, Worker};

type Column = (i32, i32);
type Target = (Dim, Column);
const FIRST: i32 = (SHAPE.min_y + SHAPE.height) / 16;
const IN_FLIGHT: usize = 4;

#[derive(Copy, Clone, PartialEq, Eq)]
struct Source {
    dim: Dim,
    /// Offset in sections from the receiver's origin to this owner.
    offset: i32,
    last: i32,
}

impl Source {
    fn new(dim: Dim, upper: &Window, lower: &Window, end: i32) -> Option<Self> {
        if end < FIRST * 16 || lower.world_id != upper.world_id {
            return None;
        }
        let offset: i32 = (&upper.origin - &lower.origin).try_into().ok()?;
        // Owners are disjoint active windows. Bound the difference before
        // any narrow arithmetic; unrelated arbitrary-precision Ys never alias.
        if !(SHAPE.height..=end - SHAPE.min_y).contains(&offset) {
            return None;
        }
        Some(Self {
            dim,
            offset: offset / 16,
            last: end / 16,
        })
    }

    fn receives(&self, sy: i32) -> bool {
        (FIRST..=self.last).contains(&(self.offset + sy))
    }
}

#[derive(Default)]
pub(super) struct Projection {
    /// Weak identity distinguishes a reopened/reused dimension slot, without
    /// pinning the previous frame's store or writer.
    owners: HashMap<Dim, Weak<SaveDir>>,
    links: HashMap<Dim, Vec<Source>>,
    /// Only resident edited source columns or their pending writer snapshots.
    edited: HashSet<Target>,
    retired: HashSet<Dim>,
    queue: VecDeque<Target>,
    dirty: HashSet<Target>,
    running: HashSet<Target>,
    /// At retirement, also remember reads/protos already in flight. A later
    /// admission can have read disk before the retiring owner's commit.
    late: HashSet<Target>,
    worker: Option<Worker>,
    sweep: u8,
}

impl Game<'_> {
    /// The old world is about to be dropped. Remember edits from this last
    /// tick after its unload hooks, including a roof both placed and retired
    /// between projection passes.
    pub(in crate::game) fn remember_retiring_sky(&mut self) {
        if let Some(changes) = &self.world.chunks.frame_sky_changes {
            self.levels
                .frame_sky
                .edited
                .extend(changes.sections.iter().map(|&(x, _, z)| (self.dim, (x, z))));
            self.levels.frame_sky.retired.insert(self.dim);
        }
    }

    pub(super) fn tick_frame_sky(&mut self) -> Result<()> {
        if self.levels.maxless_windows.is_empty()
            && self.levels.frame_sky.owners.is_empty()
            && self.levels.frame_sky.worker.is_none()
        {
            return Ok(());
        }
        let mut projection = std::mem::take(&mut self.levels.frame_sky);
        let result = projection.tick(self);
        self.levels.frame_sky = projection;
        result
    }

    fn sky_level(&self, dim: Dim) -> Option<(&World, &Streaming, &Arc<SaveDir>)> {
        if self.dim == dim {
            return Some((&self.world, &self.streaming, &self.save));
        }
        let p = self.levels.parked.get(&dim)?;
        Some((&p.world, &p.streaming, &p.save))
    }

    fn sky_level_mut(&mut self, dim: Dim) -> Option<(&mut World, &mut Streaming)> {
        if self.dim == dim {
            return Some((&mut self.world, &mut self.streaming));
        }
        let p = self.levels.parked.get_mut(&dim)?;
        Some((&mut p.world, &mut p.streaming))
    }
}

impl Projection {
    fn enqueue(&mut self, key: Target) {
        if self.dirty.insert(key) {
            self.queue.push_back(key);
        }
    }

    fn topology(&mut self, game: &Game<'_>, dims: &[Dim]) -> Result<()> {
        if self.owners.len() == dims.len()
            && dims.iter().all(|dim| {
                self.owners
                    .get(dim)
                    .zip(game.sky_level(*dim))
                    .is_some_and(|(owner, (_, _, save))| owner.as_ptr() == Arc::as_ptr(save))
            })
        {
            return Ok(());
        }

        let old = std::mem::take(&mut self.links);
        let previous = std::mem::take(&mut self.owners);
        for &dim in dims {
            let Some((_, _, save)) = game.sky_level(dim) else {
                continue;
            };
            let Some(store) = save.maxless_store() else {
                continue;
            };
            let Some(lower) = game.maxless_frame(dim) else {
                continue;
            };
            self.owners.insert(dim, Arc::downgrade(save));
            let mut sources: Vec<_> = dims
                .iter()
                .filter_map(|&source| {
                    Source::new(
                        source,
                        game.maxless_frame(source)?,
                        lower,
                        store.sky_probe_end(),
                    )
                })
                .collect();
            if !sources.is_empty() {
                sources.sort_unstable_by_key(|s| s.offset);
                self.links.insert(dim, sources);
            }
        }
        let recorded = std::mem::take(&mut self.edited);
        let retired = std::mem::take(&mut self.retired);
        self.edited
            .extend(recorded.iter().copied().filter(|(dim, _)| {
                previous
                    .get(dim)
                    .zip(self.owners.get(dim))
                    .is_some_and(|(a, b)| Weak::ptr_eq(a, b))
            }));
        let sources: HashSet<_> = self.links.values().flatten().map(|s| s.dim).collect();
        self.edited.retain(|(dim, _)| sources.contains(dim));
        for dim in sources {
            let Some((world, _, save)) = game.sky_level(dim) else {
                continue;
            };
            self.edited.extend(
                world
                    .modified
                    .iter()
                    .copied()
                    .chain(save.pending_maxless_columns()?)
                    .map(|col| (dim, col)),
            );
        }
        for &dim in dims {
            let same_owner = |d| {
                previous
                    .get(&d)
                    .zip(self.owners.get(&d))
                    .is_some_and(|(a, b)| Weak::ptr_eq(a, b))
            };
            let current = self.links.get(&dim);
            if old.get(&dim) == current
                && same_owner(dim)
                && current.into_iter().flatten().all(|s| same_owner(s.dim))
            {
                continue;
            }
            let paired = current.is_some();
            let old_sources = old.get(&dim).map_or(&[][..], Vec::as_slice);
            let unknown = old_sources
                .iter()
                .any(|s| !same_owner(s.dim) && !retired.contains(&s.dim));
            let Some((world, stream, _)) = game.sky_level(dim) else {
                continue;
            };
            for &(source, col) in &recorded {
                if old_sources.iter().any(|s| s.dim == source) {
                    if stream.frame_sky(world, col).is_some() {
                        self.enqueue((dim, col));
                    }
                    if stream.has_pending_frame_sky(col) {
                        self.late.insert((dim, col));
                    }
                }
            }
            if unknown || paired {
                // A newly paired owner may already have columns resident. A
                // world removed outside the controlled retirement hooks gets a
                // conservative resnapshot, too.
                for col in stream.frame_sky_columns(world) {
                    if unknown || self.has_upper_column(game, dim, col) {
                        self.enqueue((dim, col));
                    }
                }
                for col in stream.pending_frame_sky() {
                    if unknown || self.has_upper_column(game, dim, col) {
                        self.late.insert((dim, col));
                    }
                }
            }
        }
        self.dirty.retain(|(dim, _)| self.owners.contains_key(dim));
        Ok(())
    }

    fn has_upper_column(&self, game: &Game<'_>, dim: Dim, col: Column) -> bool {
        self.links.get(&dim).is_some_and(|sources| {
            sources.iter().any(|s| {
                game.sky_level(s.dim).is_some_and(|(upper, _, save)| {
                    upper.chunks.contains_key(&col) || save.has_pending_region_write(col)
                })
            })
        })
    }

    /// A clean upper admission is already represented by the same procedural
    /// or durable geometry in a freshly loaded lower column.
    fn needs_live_source(&self, dim: Dim, col: Column) -> bool {
        self.links
            .get(&dim)
            .is_some_and(|sources| sources.iter().any(|s| self.edited.contains(&(s.dim, col))))
    }

    /// One notice for a whole source column, or for one section within it.
    /// Record unfinished lower reads too: a column can be generated before
    /// the source edit and admitted only after the upper column unloads.
    fn source_changed(&mut self, game: &Game<'_>, source: Dim, col: Column, section: Option<i32>) {
        for (&dim, sources) in &self.links {
            if !sources
                .iter()
                .any(|s| s.dim == source && section.is_none_or(|y| s.receives(y)))
            {
                continue;
            }
            let Some((world, stream, _)) = game.sky_level(dim) else {
                continue;
            };
            if stream.frame_sky(world, col).is_some() {
                let key = (dim, col);
                let new = self.dirty.insert(key);
                if section.is_some() {
                    // Promote an actual edit ahead of initial population of a
                    // large view. The set coalesces obsolete queue entries.
                    self.queue.push_front(key);
                } else if new {
                    self.queue.push_back(key);
                }
            }
            if stream.has_pending_frame_sky(col) {
                self.late.insert((dim, col));
            }
        }
    }

    fn changes(&mut self, game: &mut Game<'_>, dims: &[Dim]) {
        for &dim in dims {
            let source = self.links.values().flatten().any(|s| s.dim == dim);
            let watch =
                self.links.contains_key(&dim) || source || self.late.iter().any(|(d, _)| *d == dim);
            let Some((world, _)) = game.sky_level_mut(dim) else {
                continue;
            };
            let changes = world.chunks.frame_sky_changes.take();
            if watch {
                world.chunks.frame_sky_changes = Some(Default::default());
            }
            let Some(changes) = changes else {
                continue;
            };
            if source {
                for (cx, sy, cz) in changes.sections {
                    self.edited.insert((dim, (cx, cz)));
                    self.source_changed(game, dim, (cx, cz), Some(sy));
                }
            }
            for col in changes.columns {
                if source && self.edited.contains(&(dim, col)) {
                    self.source_changed(game, dim, col, None);
                }
                let target = (dim, col);
                let Some((world, stream, _)) = game.sky_level(dim) else {
                    continue;
                };
                if stream.frame_sky(world, col).is_none() {
                    self.dirty.remove(&target);
                    continue;
                }
                if self.needs_live_source(dim, col) || self.late.contains(&target) {
                    self.enqueue(target);
                }
            }
        }
        // A view may wait as a proto for a later full admission. Collect old
        // cursors periodically, without walking the streamer's ring each tick.
        self.sweep = self.sweep.wrapping_add(1);
        if self.sweep.is_multiple_of(32) {
            let mut durable = Vec::new();
            self.edited.retain(|&(dim, col)| {
                let live = game.sky_level(dim).is_some_and(|(world, _, save)| {
                    world.chunks.contains_key(&col) || save.has_pending_region_write(col)
                });
                if !live {
                    durable.push((dim, col));
                }
                live
            });
            // A lower read may have begun between the upper eviction and its
            // commit. Guard those outstanding reads before forgetting this key.
            for (dim, col) in durable {
                self.source_changed(game, dim, col, None);
            }
            self.late.retain(|&(dim, col)| {
                game.sky_level(dim)
                    .is_some_and(|(_, stream, _)| stream.has_pending_frame_sky(col))
            });
        }
        if self.queue.len() > self.dirty.len() * 2 + 32 {
            let mut seen = HashSet::new();
            self.queue
                .retain(|key| self.dirty.contains(key) && seen.insert(*key));
        }
    }

    fn request(&self, game: &Game<'_>, target: Target) -> Result<Option<Request>> {
        let (dim, col) = target;
        let Some((world, stream, save)) = game.sky_level(dim) else {
            return Ok(None);
        };
        let Some(before) = stream.frame_sky(world, col) else {
            return Ok(None);
        };
        let mut live = Vec::new();
        let mut wait = Vec::new();
        for source in self.links.get(&dim).into_iter().flatten() {
            let Some((world, _, upper)) = game.sky_level(source.dim) else {
                continue;
            };
            let chunk = match world.chunks.get(&col) {
                Some(chunk) => chunk.clone(),
                None => {
                    let Some(queued) = upper.pending_maxless_column(col)? else {
                        if upper.has_pending_region_write(col) {
                            wait.push(upper.clone());
                        }
                        continue;
                    };
                    queued
                }
            };
            let first = chunk.min_y() / 16;
            for (i, section) in chunk.sections.iter().enumerate() {
                let sy = first + i as i32;
                if source.receives(sy) {
                    live.push((source.offset + sy, section.clone()));
                }
            }
        }
        Ok(Some(Request {
            target,
            before: before.clone(),
            save: save.clone(),
            live,
            wait,
        }))
    }

    fn tick(&mut self, game: &mut Game<'_>) -> Result<()> {
        let mut dims: Vec<_> = std::iter::once(Dim::Overworld)
            .chain(game.levels.maxless_windows.keys().copied())
            .filter(|d| game.sky_level(*d).is_some())
            .collect();
        self.topology(game, &dims)?;
        self.changes(game, &dims);
        if let Some(worker) = &self.worker {
            loop {
                let reply = match worker.replies.try_recv() {
                    Ok(reply) => reply,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        return Err("Maxless daylight worker stopped".into());
                    }
                };
                self.running.remove(&reply.target);
                if self.dirty.contains(&reply.target) {
                    continue;
                }
                let (dim, col) = reply.target;
                match reply.boundary {
                    Ok(next) => {
                        if let Some((world, stream)) = game.sky_level_mut(dim) {
                            stream.replace_frame_sky(world, col, &reply.before, next);
                        }
                    }
                    Err(reason) => {
                        if let Some((world, stream, save)) = game.sky_level(dim)
                            && stream
                                .frame_sky(world, col)
                                .is_some_and(|at| Arc::ptr_eq(at, &reply.before))
                        {
                            // Preserve the backend's latched StorageFailed at the tick boundary.
                            save.check_storage()?;
                            return Err(reason.into());
                        }
                    }
                }
            }
        }
        let limit = self.queue.len().min(32);
        for _ in 0..limit {
            if self.running.len() >= IN_FLIGHT {
                break;
            }
            let Some(key) = self.queue.pop_front() else {
                break;
            };
            if !self.dirty.contains(&key) {
                continue;
            }
            if self.running.contains(&key) {
                self.queue.push_back(key);
                continue;
            }
            self.dirty.remove(&key);
            let Some(request) = self.request(game, key)? else {
                continue;
            };
            let worker = match &self.worker {
                Some(worker) => worker,
                None => self.worker.insert(Worker::new(game.pack.assets.registry)?),
            };
            worker
                .requests
                .try_send(request)
                .map_err(|_| "Maxless daylight worker unavailable")?;
            self.running.insert(key);
        }
        if self.links.is_empty()
            && self.late.is_empty()
            && self.dirty.is_empty()
            && self.running.is_empty()
        {
            self.worker = None;
            if game.levels.maxless_windows.is_empty() {
                for dim in dims.drain(..) {
                    if let Some((world, _)) = game.sky_level_mut(dim) {
                        world.chunks.frame_sky_changes = None;
                    }
                }
                self.owners.clear();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::maxless::BigInt;

    #[test]
    fn only_disjoint_sections_below_the_receivers_own_sun_project() {
        let origin = BigInt::from(1) << 600usize;
        let lower = Window {
            world_id: [1; 16],
            origin,
            spawn_origin: 0.into(),
            settings: Default::default(),
        };
        let mut upper = Window {
            origin: &lower.origin + SHAPE.height,
            ..lower.clone()
        };
        let end = FIRST * 16 + 11;
        let source = Source::new(Dim::Nether, &upper, &lower, end).unwrap();
        assert!(source.receives(SHAPE.min_y / 16)); // intersects the plane
        assert!(!source.receives(SHAPE.min_y / 16 + 1)); // entirely above the plane
        assert!(Source::new(Dim::Nether, &upper, &lower, FIRST * 16 - 1).is_none());
        upper.world_id = [2; 16];
        assert!(Source::new(Dim::Nether, &upper, &lower, end).is_none());
        upper.world_id = lower.world_id;
        upper.origin += BigInt::from(1) << 64usize;
        assert!(Source::new(Dim::Nether, &upper, &lower, 4415).is_none());
        upper.origin = &lower.origin + 128;
        assert!(Source::new(Dim::Nether, &upper, &lower, 4415).is_none());
    }
}
