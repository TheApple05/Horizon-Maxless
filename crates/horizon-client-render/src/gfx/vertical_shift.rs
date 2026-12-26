//! Re-address already uploaded, section-relative geometry during a continuous
//! vertical move. Only the resident table and its spatial indices move. Vertex
//! arena ranges, flat draw ranges and translucent index buffers stay allocated.
use super::{MeshFacts, Renderer, SectionKey};
use crate::fast_hash::FxHashSet;

/// Skip the end sections in both views: their outer face and lighting may
/// have been computed against missing neighbors. Every retained section has
/// a full one-section halo in both layouts.
fn destination((x, sy, z): SectionKey, stride: i32, count: i32) -> Option<SectionKey> {
    let new = sy.checked_sub(stride)?;
    let inside = 1..count - 1;
    (inside.contains(&sy) && inside.contains(&new)).then_some((x, new, z))
}

fn shifted(entries: &[([i32; 3], u32)], delta: i32) -> Vec<([i32; 3], u32)> {
    entries
        .iter()
        .map(|&([x, y, z], id)| ([x, y - delta, z], id))
        .collect()
}

impl Renderer {
    /// A genuine section is arriving in place of temporary window padding.
    /// The next successful upload will restore the detail bit.
    pub fn uncover_window_section(&mut self, key: SectionKey) {
        self.set_detail(key, false);
    }

    /// Previously drawn sections for which all the mesh inputs survive a
    /// vertical move. Record the new keys before the old job queues go away.
    pub fn settled_shift_meshes(
        &self,
        retained: &FxHashSet<(i32, i32)>,
        delta: i32,
        pending: impl Fn(SectionKey) -> bool,
    ) -> Vec<SectionKey> {
        // Mod callbacks may use frame-local positions or block entity
        // snapshots. Keep showing the old geometry but let those jobs rerun.
        if self.capture_copies.is_some()
            || crate::mesher::has_section_geometry()
            || crate::mesher::has_custom_block_tint_sources()
            || delta == 0
            || delta % 16 != 0
        {
            return Vec::new();
        }
        let count = self.layout.sections() as i32;
        self.sections
            .iter()
            .filter_map(|(old, section, _)| {
                let new = destination(old, delta / 16, count)?;
                let (x, _, z) = old;
                if section.leaving.is_some()
                    || pending(old)
                    || !(-1..=1).all(|dx| (-1..=1).all(|dz| retained.contains(&(x + dx, z + dz))))
                {
                    return None;
                }
                Some(new)
            })
            .collect()
    }

    /// Like remove_columns, retaining only the overlap for which the caller
    /// installs matching block snapshots in the same packet turn. The next
    /// server packet can replace any of these provisional meshes normally.
    pub fn shift_columns(
        &mut self,
        gone: &FxHashSet<(i32, i32)>,
        retained: &FxHashSet<(i32, i32)>,
        delta: i32,
    ) {
        // Scene capture requires CPU copies with the original key layout.
        // A capture or an unaligned delta takes the ordinary rebuild path.
        let count = self.layout.sections() as i32;
        if delta == 0
            || delta % 16 != 0
            || delta.unsigned_abs() >= count as u32 * 16
            || self.capture_copies.is_some()
        {
            self.remove_columns(gone.iter().copied());
            return;
        }
        let stride = delta / 16;
        let keys: Vec<_> = self
            .sections
            .iter()
            .filter_map(|(old, section, bounds)| {
                let column = (old.0, old.2);
                if section.leaving.is_some()
                    || !gone.contains(&column)
                    || !retained.contains(&column)
                {
                    return None;
                }
                Some((old, destination(old, stride, count)?, bounds))
            })
            .collect();

        // Detach everything before re-inserting any key. An upward shift
        // often reuses the very same keys a lower slab previously occupied.
        let mut moved = Vec::with_capacity(keys.len());
        for (old, new, bounds) in keys {
            let Some(mut section) = self.sections.remove(old) else {
                continue;
            };
            if let (Some(gpu), Some(id)) = (&mut self.gpu_culling, section.gpu_id.take()) {
                gpu.records.remove(id);
            }
            self.ray_mark(old);
            let entities = self
                .block_entities
                .get(&old)
                .map_or_else(Vec::new, |v| shifted(v, delta));
            let lights = self
                .light_blocks
                .get(&old)
                .map_or_else(Vec::new, |v| shifted(v, delta));
            let visibility = self.occlusion.section_visibility(old);
            moved.push((new, section, bounds, entities, lights, visibility));
        }
        self.remove_columns(gone.iter().copied());
        for (key, section, bounds, entities, lights, visibility) in moved {
            let facts = MeshFacts {
                visibility,
                block_entities: &entities,
                lights: &lights,
                bounds,
                empty: false,
            };
            // This mesh is already visible. A section that arrived over
            // distant terrain has no vanilla upload timestamp. Registering
            // a fresh upload would fade it in from fog again.
            self.set_mesh_facts(key, &facts);
            self.release_section(key);
            if let Some(when) = section.uploaded {
                self.section_uploaded.insert(key, when);
            }
            let fade = section.fading;
            self.after_mesh(key, &facts, Some(section), fade);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_requires_both_halos_and_preserves_world_positions() {
        for count in [24, 40] {
            for stride in [-32i32, -24, -16, -8, 8, 16, 24, 32] {
                let mut moved = 0;
                for y in 0..count {
                    let old = (-2, y, 3);
                    if let Some(key) = destination(old, stride, count) {
                        assert_eq!(destination(key, -stride, count), Some(old));
                        assert_eq!(key.1 * 16 + stride * 16, old.1 * 16);
                        let block = ([old.0 * 16, y * 16 - 57, old.2 * 16], 847);
                        let expected = ([key.0 * 16, key.1 * 16 - 57, key.2 * 16], 847);
                        assert_eq!(shifted(&[block], stride * 16), [expected]);
                        moved += 1;
                    }
                }
                assert_eq!(moved, (count - 2 - stride.abs()).max(0));
            }
        }
        assert!(destination((0, 8, 0), 8, 24).is_none());
        assert!(destination((0, 15, 0), -8, 24).is_none());
    }
}
