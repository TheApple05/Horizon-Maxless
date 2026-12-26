//! Publish complete columns of the new view as they finish. The old
//! allocations remain owned by the old scene until the handoff ends, so
//! a reversal never needs a third scene or a copy of an arena page.
use super::handoff::Retained;
use super::{DVec3, DrawKey, Duration, FxHashSet, Instant, Renderer, Tile, TileKey, Tiles};

const INTERVAL: Duration = Duration::from_millis(80);

// Four chunks is the finest publication unit. A bigger tile binds
// only the cells it actually spans, never the opposite side of the view.
// All footprints are aligned powers of two, so overlapping ones nest.
const BASE: u8 = 2;

#[derive(Default)]
pub(super) struct Regions {
    last: Option<Instant>,
    levels: u32,
    wide: FxHashSet<TileKey>,
    published: FxHashSet<TileKey>,
}

fn ancestor(key: TileKey, level: u8) -> TileKey {
    let shift = level - key.level;
    TileKey {
        x: key.x >> shift,
        z: key.z >> shift,
        level,
    }
}

impl Regions {
    pub(super) fn for_scene<M>(tiles: &Tiles<M>) -> Self {
        let mut regions = Self::default();
        for (key, _) in tiles.active_tiles() {
            regions.admit(key.tile);
        }
        regions
    }

    pub(super) fn mixed(&self) -> bool {
        !self.published.is_empty()
    }

    /// The color, depth, shadow and water passes must never split a
    /// single allocation across ownership boundaries. These footprints
    /// only grow for the lifetime of the handoff.
    pub(super) fn admit(&mut self, key: TileKey) {
        if key.level <= BASE || !self.wide.insert(key) {
            return;
        }
        self.levels |= 1 << key.level;
        // A coarsening can straddle a previously completed group. Keep
        // every unrelated publication, even at smaller levels.
        self.published
            .retain(|done| done.level >= key.level || ancestor(*done, key.level) != key);
    }

    pub(super) fn group(&self, key: TileKey) -> TileKey {
        let floor = key.level.max(BASE);
        let mut levels = self.levels & (u32::MAX << (floor + 1));
        while levels != 0 {
            let level = levels.ilog2() as u8;
            let parent = ancestor(key, level);
            if self.wide.contains(&parent) {
                return parent;
            }
            levels &= !(1 << level);
        }
        ancestor(key, floor)
    }

    pub(super) fn showing(&self, key: TileKey) -> bool {
        self.mixed() && self.published.contains(&self.group(key))
    }

    pub(super) fn heap_bytes(&self) -> usize {
        (self.published.capacity() + self.wide.capacity()) * (size_of::<TileKey>() + 1)
    }

    pub(super) fn publish(&mut self, targets: &[(TileKey, bool)]) {
        // A target includes known air. A failed read is never complete.
        // Do not let a new edit or change of focus restore stale geometry
        // after this group has already moved to the live scene.
        for &(key, _) in targets {
            self.admit(key);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxless_scene_handoff_counts_only_the_regions_a_wide_tile_can_reach() {
        let mut r = Regions::default();
        let key = |x, z, level| TileKey { x, z, level };
        let here = key(1, -4, 0);
        let twin = key(2, -2, 0);
        let across = key(5, -4, 0);
        // A 16-chunk tile in the distance must not force a 16-chunk
        // publication grid on two unrelated islands nearer the eye.
        let far = key(1, -1, 4);
        let within = key(22, -13, 0);
        r.publish(&[(here, true), (across, false), (far, true), (within, false)]);
        assert!(r.showing(here) && r.showing(twin));
        assert!(!r.showing(across));
        assert!(!r.showing(far) && !r.showing(within));
        r.publish(&[(across, true), (within, true), (far, true)]);
        assert!(r.showing(across) && r.showing(far) && r.showing(within));
        let joined = key(0, -1, 3);
        r.admit(joined);
        assert!(!r.showing(here) && !r.showing(across));
        assert!(r.showing(far) && r.showing(within));
        r.publish(&[(joined, true), (twin, false)]);
        assert!(!r.showing(here));
        r.publish(&[(joined, true), (twin, true)]);
        assert!(r.showing(here) && r.showing(across));
    }

    #[test]
    fn maxless_scene_handoff_groups_follow_outermost_aligned_footprints() {
        let mut r = Regions::default();
        let wide = [
            TileKey {
                x: -8,
                z: 5,
                level: 3,
            },
            TileKey {
                x: -2,
                z: 1,
                level: 5,
            },
            TileKey {
                x: 1,
                z: -1,
                level: 4,
            },
            TileKey {
                x: -1,
                z: -1,
                level: crate::lod::MAX_LEVEL,
            },
        ];
        for &key in &wide {
            r.admit(key);
        }
        for x in -80..80 {
            for z in -64..64 {
                let k = TileKey { x, z, level: 0 };
                let expected = wide
                    .iter()
                    .filter(|k| {
                        let width = 1_i32 << k.level;
                        (x.div_euclid(width), z.div_euclid(width)) == (k.x, k.z)
                    })
                    .max_by_key(|k| k.level)
                    .copied()
                    .unwrap_or(TileKey {
                        x: x.div_euclid(4),
                        z: z.div_euclid(4),
                        level: BASE,
                    });
                assert_eq!(r.group(k), expected);
            }
        }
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
    pub(super) fn destination(&self, old: DrawKey) -> Option<(DrawKey, i32)> {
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
            old.regions.admit(key);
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
            || self.lod_pending.as_ref().is_some_and(|p| {
                // An unuploaded, wider replacement must not redraw an
                // older island over a published child containing air.
                self.shared_lod_handoff()
                    || p.cutout.is_some()
                    || p.meshes
                        .keys()
                        .chain(&p.removed)
                        .any(|k| k.level > BASE && !old.regions.wide.contains(k))
            })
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
        // A pending cutout is global, but unrelated distant uploads and
        // removals need only block the groups that contain those tiles.
        if let Some(batch) = self.lod_pending.as_ref() {
            targets.extend(
                batch
                    .meshes
                    .keys()
                    .chain(&batch.removed)
                    .map(|&k| (k, false)),
            );
        }
        for (key, tile) in self.lods.active_tiles() {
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
        old.regions.publish(&targets);
    }
}
