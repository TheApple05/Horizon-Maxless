//! Publish complete columns of the new view as they finish. The old
//! allocations remain owned by the old scene until the handoff ends, so
//! a reversal never needs a third scene or a copy of an arena page.
use super::handoff::Retained;
use super::{DVec3, DrawKey, Duration, FxHashSet, Instant, Renderer, Tile, TileKey, Tiles};

const INTERVAL: Duration = Duration::from_millis(80);

#[derive(Default)]
pub(super) struct Regions {
    last: Option<Instant>,
    level: u8,
    published: FxHashSet<(i32, i32)>,
}

impl Regions {
    pub(super) fn mixed(&self) -> bool {
        !self.published.is_empty()
    }

    /// A newly admitted coarser parent cannot straddle two generations.
    /// Widen the grid before showing it. Its children stay on the same side.
    pub(super) fn accommodate(&mut self, level: u8) {
        if level > self.level {
            self.published.clear();
            self.level = level;
        }
    }

    fn group(&self, key: TileKey) -> (i32, i32) {
        let shift = self.level - key.level;
        (key.x >> shift, key.z >> shift)
    }

    fn showing(&self, key: TileKey) -> bool {
        self.mixed() && key.level <= self.level && self.published.contains(&self.group(key))
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.published.capacity() * (size_of::<(i32, i32)>() + 1)
    }

    pub(super) fn publish(&mut self, targets: &[(TileKey, bool)]) {
        // A target includes known air. A failed read is never complete.
        // Do not let a new edit or change of focus restore stale geometry
        // after this group has already moved to the live scene.
        let mut ready = FxHashSet::default();
        let mut blocked = FxHashSet::default();
        for &(key, finished) in targets {
            let cell = self.group(key);
            if finished {
                ready.insert(cell);
            } else {
                blocked.insert(cell);
            }
        }
        self.published
            .extend(ready.into_iter().filter(|cell| !blocked.contains(cell)));
    }
}

impl<M> Retained<M> {
    /// The retained key and the camera offset needed to draw it.
    fn source(&self, key: DrawKey) -> Option<(DrawKey, i32)> {
        if !self.visible {
            return None;
        }
        if !self.regions.showing(key.tile) {
            return Some((key, self.shift));
        }
        if self.confirmed.contains(&key) {
            key.donor(self.shift)
        } else {
            None
        }
    }

    /// Inverse of source, including the height-key change for a confirmed
    /// slab. Filters out replaced faces instead of drawing both windows.
    fn destination(&self, old: DrawKey) -> Option<(DrawKey, i32)> {
        if !self.regions.showing(old.tile) {
            return Some((old, self.shift));
        }
        let (key, shift) = old.donor(-self.shift)?;
        self.confirmed.contains(&key).then_some((key, -shift))
    }
}

impl<M> Tiles<M> {
    pub(super) fn previous_draw(&self, key: DrawKey) -> Option<(DrawKey, i32)> {
        self.retained.as_ref()?.source(key)
    }

    /// Shadows, water, the color pass and captures resolve the very same
    /// owner. Confirmed allocations are borrowed until the final move.
    pub(in crate::gfx) fn presented_tiles(
        &self,
        camera: DVec3,
    ) -> impl Iterator<Item = (DrawKey, &Tile<M>, DVec3)> {
        let old = self.retained.as_deref().filter(|old| old.visible);
        self.active_tiles()
            .filter(move |(key, _)| old.is_none_or(|s| s.regions.showing(key.tile)))
            .map(move |(key, tile)| (key, tile, camera))
            .chain(old.into_iter().flat_map(move |s| {
                s.scene.active_tiles().filter_map(move |(key, tile)| {
                    let (draw, shift) = s.destination(key)?;
                    Some((draw, tile, camera + DVec3::Y * f64::from(shift)))
                })
            }))
    }

    pub(super) fn admit_level(&mut self, key: TileKey) {
        if let Some(old) = &mut self.retained {
            old.regions.accommodate(key.level);
        }
    }
}

impl Renderer {
    /// Count only the current presentation owners, before frustum and
    /// occlusion tests. Allocated buffers include hidden reservations.
    pub fn presentable_lod_quads(&self) -> u64 {
        self.lods
            .presented_tiles(DVec3::ZERO)
            .filter(|(_, tile, _)| tile.shown.is_some() || (tile.alone && tile.dying.is_some()))
            .map(|(_, tile, _)| {
                let mesh = tile.drawn();
                u64::from(mesh.solid) + u64::from(mesh.translucent)
            })
            .sum()
    }

    pub fn lod_published_regions(&self) -> usize {
        self.lods
            .retained
            .as_ref()
            .map_or(0, |s| s.regions.published.len())
    }

    /// Switch a region only after all its target leaves, cutouts and
    /// adjacent bands are available, including uploads and both fades.
    pub fn publish_lod_regions(&mut self, lod: &crate::lod::Lod) {
        let Some(old) = self.lods.retained.as_ref() else {
            return;
        };
        let now = Instant::now();
        if !old.visible
            || old.expired(now)
            || self.lod_pending.is_some()
            || old
                .regions
                .last
                .is_some_and(|t| now.saturating_duration_since(t) < INTERVAL)
        {
            return;
        }
        self.lods.retained.as_mut().unwrap().regions.last = Some(now);
        let Some(mut targets) = lod.window_targets() else {
            return;
        };
        let mut level = targets
            .iter()
            .map(|(key, _)| key.level)
            .max()
            .unwrap_or(0)
            .max(2);
        for (key, tile) in self.lods.active_tiles() {
            level = level.max(key.tile.level);
            if tile.previous.is_some()
                || tile.dying.is_some()
                || tile
                    .shown
                    .is_none_or(|t| now.saturating_duration_since(t) < super::FADE)
            {
                targets.push((key.tile, false));
            }
        }
        let old = self.lods.retained.as_mut().unwrap();
        old.regions.accommodate(level);
        old.regions.publish(&targets);
    }
}
