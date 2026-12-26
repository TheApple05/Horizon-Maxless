//! When the entire old scene no longer fits, keep the closest complete
//! groups. Never exceed the usual cap, even briefly to build this index.
//! Water, crossing faces, stand-ins and all solid slabs of a horizontal
//! tile are admitted as one unit.
use super::{ARENA_BYTES, DrawKey, FxHashSet, Renderer, TILES, vertex_bytes};
use std::collections::BinaryHeap;

pub(super) fn distance(key: DrawKey, (x, z): (i32, i32)) -> u64 {
    let stride = 1_i64 << key.tile.level;
    let gap = |n: i32, c: i32| {
        let d = i64::from(n) * stride - i64::from(c);
        d.max(1 - d - stride).clamp(0, i64::from(i32::MAX)) as u64
    };
    let height = u64::from(key.dy.unsigned_abs().saturating_sub(320) / 16);
    gap(key.tile.x, x).pow(2) + gap(key.tile.z, z).pow(2) + height.pow(2)
}

fn choose(
    center: (i32, i32),
    groups: impl Iterator<Item = (DrawKey, usize, u64)>,
    slots: usize,
    limit: u64,
) -> FxHashSet<DrawKey> {
    let mut nearest = BinaryHeap::new();
    for (key, count, size) in groups {
        if size > limit || count > slots {
            continue;
        }
        // Sparse adjacent bands have no stand-in at any resolution.
        // Reserve their central footprints before spending the rest on
        // the horizontal horizon. Still charge real bytes and all slices.
        let rank = if key.dy == 0 {
            distance(key, center)
        } else {
            16 * 16 + distance(DrawKey::from(key.tile), center) / 4
        };
        let item = (rank, key, count, size);
        if nearest.len() < slots {
            nearest.push(item);
        } else if let Some(mut last) = nearest.peek_mut()
            && item < *last
        {
            *last = item;
        }
    }
    // Spend the byte budget in a deterministic order. A large group
    // that does not fit must not displace a later, smaller one.
    let (mut left, mut bytes) = (slots, limit);
    let mut kept = FxHashSet::default();
    for (_, key, count, size) in nearest.into_sorted_vec() {
        if count <= left && size <= bytes {
            kept.insert(key);
            left -= count;
            bytes -= size;
        }
    }
    kept
}

impl Renderer {
    pub(super) fn bounded_scene(&mut self, center: (i32, i32)) -> Option<(u64, u64)> {
        if let Some(cost) = self.whole_scene_cost() {
            return Some(cost);
        }
        let before = &self.lods;
        let groups = before
            .iter()
            .map(|(&key, tile)| (DrawKey::from(key), tile))
            .chain(before.vertical.iter().map(|(&key, tile)| (key, tile)))
            .filter(|(_, t)| t.shown.is_some())
            .map(|(key, root)| {
                let pieces = before
                    .grid
                    .levels()
                    .filter(|_| key.dy == 0)
                    .filter_map(|dy| before.slices.get(&DrawKey { dy, ..key }));
                let mut size = 0u64;
                let mut count = 0;
                for tile in std::iter::once(root).chain(pieces) {
                    count += 1;
                    size = size.saturating_add(vertex_bytes(&tile.mesh));
                    if let Some(p) = &tile.previous {
                        size = size.saturating_add(vertex_bytes(&p.mesh));
                    }
                }
                (key, count, size)
            });
        let keep = choose(center, groups, TILES, ARENA_BYTES);
        if keep.is_empty() {
            return None;
        }
        let mut original = std::mem::take(&mut self.lods);
        self.lods.history = std::mem::take(&mut original.history);
        self.lods.grid = original.grid;
        for (key, tile) in original.into_active() {
            let group = if key.is_slice() { key.tile.into() } else { key };
            if !keep.contains(&group) {
                self.lods.history.forget(key);
                self.lod_cull_free.push(tile.cull_slot);
                self.release_tile(tile);
            } else if key.dy == 0 {
                self.lods.insert(key.tile, tile);
            } else if key.is_slice() {
                self.lods.slices.insert(key, tile);
            } else {
                self.lods.vertical.insert(key, tile);
            }
        }
        self.whole_scene_cost()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lod::TileKey;

    #[test]
    fn maxless_scene_handoff_over_budget_keeps_whole_groups_within_both_limits() {
        let key = |x| DrawKey::from(TileKey { x, z: -2, level: 0 });
        let a = key(-4);
        let b = key(-5);
        let c = key(-9);
        let far = DrawKey { dy: 640, ..a };
        let groups = [(far, 1, 3), (a, 3, 60), (c, 1, 45), (b, 1, 15)];
        let keep = |v, s, b| choose((-4, -2), v, s, b);
        assert_eq!(
            keep(groups.into_iter(), 4, 80),
            [a, b].into_iter().collect()
        );
        assert_eq!(keep(groups.into_iter(), 3, 90), [a].into_iter().collect());
        assert_eq!(
            keep(groups.into_iter(), 3, 50),
            [b, far].into_iter().collect()
        );
        assert_eq!(
            choose((-4, -2), groups.into_iter().rev(), 3, 50),
            [b, far].into_iter().collect()
        );
        assert!(keep(groups.into_iter(), 2, 1).is_empty());
        let below = DrawKey { dy: -1280, ..a };
        let horizon = key(-36);
        assert_eq!(
            choose((-4, -2), [(below, 1, 4), (horizon, 1, 4)].into_iter(), 1, 4),
            [below].into_iter().collect()
        );
        assert_eq!(distance(DrawKey::from(a.tile.parent()), (-3, -1)), 0);
    }
}
