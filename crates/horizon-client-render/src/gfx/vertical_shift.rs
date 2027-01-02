//! Re-address already uploaded, section-relative geometry during a continuous
//! vertical move. Only the resident table and its spatial indices move. Vertex
//! arena ranges, flat draw ranges and translucent index buffers stay allocated.
use super::resident::{WindowFacts, WindowStep};
use super::{FadeInputs, MeshFacts, Renderer, SectionKey, SectionMask};
use crate::fast_hash::FxHashSet;

type WindowMove = (SectionKey, u64, Option<std::time::Instant>);

/// Stream the dense preview in its original order. Only a slot explicitly
/// moved using its preview can supply metadata. Unscanned sections,
/// replacements and positions with extra data were read live instead.
fn transfers<'a>(
    steps: &'a [WindowStep],
    prepared: &'a [Option<WindowFacts>],
    live: &'a [WindowMove],
) -> impl Iterator<Item = WindowMove> + 'a {
    steps
        .iter()
        .zip(prepared)
        .filter_map(|(step, facts)| {
            let WindowStep::Prepared(key) = *step else {
                return None;
            };
            let facts = facts.as_ref().expect("a prepared slot has metadata");
            Some((key, facts.visibility, facts.uploaded))
        })
        .chain(live.iter().copied())
}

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
    /// Share the cost of reading scattered mesh allocations across the
    /// approach. Only the ordinary CPU path can transfer a slot without
    /// revisiting its mesh. Special blocks and GPU records need live data.
    pub fn prepare_window_meshes(&mut self) {
        if self.gpu_culling.is_some() || self.capture_copies.is_some() {
            return;
        }
        self.prepare_window_edges();
        self.sections.prepare_window(1024, |key, mesh| {
            (mesh.leaving.is_none()
                && !self.block_entities.contains_key(&key)
                && !self.light_blocks.contains_key(&key))
            .then(|| WindowFacts {
                uploaded: mesh.uploaded,
                visibility: self.occlusion.section_visibility(key),
                cost: mesh.window_cost(),
            })
        });
    }

    pub(super) fn reclaim_window_sections(&mut self, limit: usize) {
        for _ in 0..limit.min(self.window_reclaim.len()) {
            let mesh = self.window_reclaim.pop().unwrap();
            self.release_mesh(*mesh);
        }
    }

    /// Immediately after shift_columns only real, resident meshes have a
    /// detail bit. No empty sections are transferred to the new addresses.
    pub fn window_detail(&self, column: (i32, i32)) -> SectionMask {
        self.detail_columns
            .get(&column)
            .copied()
            .unwrap_or_default()
    }

    /// Only for authoritative air that was also air in a provisional
    /// column with no custom section geometry. No mesh needs uploading.
    /// A stale mesh moved by shift_columns remains scheduled for removal.
    pub fn confirm_window_air(&mut self, column: (i32, i32), air: SectionMask) {
        let mask = self.window_detail(column);
        self.set_column_detail(column, mask, mask | air);
    }

    /// Padded air no longer counts as detail once the incoming band
    /// contains terrain. The next actual upload restores this bit.
    pub fn uncover_window_section(&mut self, key: SectionKey) {
        self.set_detail(key, false);
    }

    /// Like remove_columns, retaining only the overlap for which the caller
    /// installs matching block snapshots in the same packet turn. The next
    /// server packet can replace any of these provisional meshes normally.
    /// `whole_view` means the client has detached every old world column.
    pub fn shift_columns(
        &mut self,
        gone: &FxHashSet<(i32, i32)>,
        retained: &FxHashSet<(i32, i32)>,
        delta: i32,
        whole_view: bool,
        mut reusable: impl FnMut((i32, i32), SectionMask),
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
        let _span = crate::spans::guard("window_shift_meshes");
        // Mod meshes and tint sources can depend on model data from
        // neighbouring columns, reloaded independently of section data.
        let stable_models = !crate::mesher::has_section_geometry()
            && !crate::mesher::has_custom_block_tint_sources();
        // Keep the section and culling tables in place. Only the sparse
        // position-dependent metadata needs temporary storage. The same
        // numeric key can name two different meshes across this change.
        let mut sections = std::mem::take(&mut self.sections);
        let mut live = Vec::with_capacity(if self.gpu_culling.is_some() {
            sections.len()
        } else {
            0
        });
        let mut moved = 0;
        let mut columns = Vec::with_capacity(retained.len());
        let accept_meshes = stable_models && self.upload_retries.is_empty();
        let mut special = Vec::new();
        let now = std::time::Instant::now();
        let translate = crate::spans::guard("window_translate_resident");
        let mut steps = vec![WindowStep::Release; sections.len()];
        let mut held = 0;
        let culling = std::mem::take(&mut self.window_culling);
        let keep_edges = stable_models && self.lods.carries_sections(delta, count as usize);
        let keep_islands = keep_edges && self.lods.carries_islands(delta, count as usize);
        let all = SectionMask::below(count as usize);
        let tracing = self.ray_scene.is_some();
        let planning = crate::spans::guard("window_plan_slots");
        for (column @ (x, z), slots) in sections.window_columns() {
            if !gone.contains(&column) {
                for &(sy, slot) in slots {
                    steps[slot as usize] = WindowStep::Move(sy);
                }
                continue;
            }
            let inside = retained.contains(&column);
            // Decide reach once for the entire column. Always include the
            // original cutout, even after a diagonal move or a reversal.
            let edges = if !keep_edges {
                SectionMask::EMPTY
            } else if inside && (!culling || keep_islands) {
                all
            } else {
                let mut mask = self.lods.required_edges(column, count as usize, delta);
                if inside {
                    mask |=
                        self.occlusion
                            .visible_column(column, count as usize, SectionMask::EMPTY);
                }
                mask
            };
            let mut detail = SectionMask::EMPTY;
            let mut candidates = SectionMask::EMPTY;
            for &(sy, slot) in slots {
                let old = (x, sy, z);
                if tracing {
                    self.ray_mark(old);
                }
                let prepared = self.gpu_culling.is_none() && sections.window_facts(slot).is_some();
                if !prepared && sections.get(slot).leaving.is_some() {
                    continue;
                }
                let next = destination(old, stride, count).filter(|_| inside);
                let Some(new) = next else {
                    // The graph may still be valid after the eye enters a
                    // new section. Keep its full reach in every direction,
                    // plus the original openings while flying diagonally.
                    if edges.contains(sy as usize)
                        && (prepared || !self.block_entities.contains_key(&old))
                    {
                        steps[slot as usize] = WindowStep::Hold;
                        held += 1;
                    }
                    continue;
                };
                moved += 1;
                detail.insert(new.1 as usize);
                if prepared {
                    candidates.insert(old.1 as usize);
                    steps[slot as usize] = WindowStep::Prepared(new);
                    continue;
                }
                steps[slot as usize] = WindowStep::Move(new.1);
                let section = sections.get(slot);
                if let (Some(gpu), Some(id)) = (&mut self.gpu_culling, section.gpu_id) {
                    gpu.records.set_section_y(id, new.1);
                    if section.gpu_fading
                        && let Some(fade_ms) = gpu.fades.fade_ms
                    {
                        let inputs = FadeInputs {
                            now,
                            fade_ms,
                            uploaded: &self.section_uploaded,
                            retiring: &self.lod_retiring,
                        };
                        // A retiring section has no scheduled end. The move
                        // clears that state, so recheck its flag on this frame.
                        gpu.fades
                            .push(section.fade_end(old, inputs).unwrap_or(now), new);
                    }
                }
                let entities = self.block_entities.get(&old);
                let lights = self.light_blocks.get(&old);
                // Only a successful, resident upload with a complete halo can
                // skip its rebuild. Model data is loaded anew from the server.
                if entities.is_none() {
                    candidates.insert(old.1 as usize);
                }
                let visibility = self.occlusion.section_visibility(old);
                if entities.is_some() || lights.is_some() {
                    special.push((
                        new,
                        visibility,
                        entities.map_or_else(Vec::new, |v| shifted(v, delta)),
                        lights.map_or_else(Vec::new, |v| shifted(v, delta)),
                    ));
                }
                live.push((new, visibility, section.uploaded));
            }
            if !detail.is_empty() {
                columns.push((column, detail, candidates));
            }
        }
        drop(planning);
        if keep_edges {
            self.lods
                .keep_previous_detail(&self.detail_columns, retained);
        }
        // After planning, mesh handles and upload times are detached
        // tables. Neither needs the other to finish before translating.
        // Both use the original times so the overlap never fades in again.
        let mut departing = None;
        let prepared = sections.take_window();
        let moved_entries = || transfers(&steps, &prepared, &live);
        let mut uploaded = std::mem::take(&mut self.section_uploaded);
        let remap = || {
            let _remap = crate::spans::guard("window_slot_remap");
            departing = Some(sections.shift_window(&steps, &prepared));
        };
        let mut timestamps = || {
            let _times = crate::spans::guard("window_timestamps");
            if whole_view {
                // Includes over 100,000 empty addresses at distance 32.
                uploaded.clear();
            } else {
                uploaded.retain(|&(x, _, z), _| !gone.contains(&(x, z)));
            }
            for (key, _, when) in moved_entries() {
                if let Some(when) = when {
                    uploaded.insert(key, when);
                }
            }
        };
        let mut clocks = || {
            if accept_meshes {
                let _clocks = crate::spans::guard("window_compile_clocks");
                for &((x, z), _, candidates) in &columns {
                    if !candidates.is_empty()
                        && (-1..=1)
                            .all(|dx| (-1..=1).all(|dz| retained.contains(&(x + dx, z + dz))))
                    {
                        reusable((x, z), candidates);
                    }
                }
            }
        };
        let large = moved >= 8192;
        // Queue all three independent jobs from the caller. A helper
        // should only do its own pass, never wait on a second helper.
        crate::par::pair(steps.len() >= 8192, remap, || {
            crate::par::pair(large, &mut timestamps, || {
                crate::spans::time("window_remove_columns", || {
                    self.remove_column_meshes(gone.iter().copied().collect())
                });
                // Only after removal can the same keys have their new
                // face connectivity. The client keeps its completed-job
                // clocks on the caller, independent of the culling graph.
                let occlusion = &mut self.occlusion;
                crate::par::pair(
                    large,
                    || {
                        let _graph = crate::spans::guard("window_connectivity");
                        for (key, visibility, _) in moved_entries() {
                            occlusion.set(key, visibility);
                        }
                    },
                    &mut clocks,
                );
            });
        });
        self.section_uploaded = uploaded;
        let removed = departing.expect("the window remap finished");
        drop(translate);
        let edges = crate::spans::guard("window_outgoing_edges");
        self.reserve_window_edges(held, retained.len());
        let mut released = std::mem::take(&mut self.window_reclaim);
        released.reserve(removed.len());
        for ((old, mut section), edge) in removed {
            // A CPU-only crossing need not write to each boxed mesh.
            // Turning GPU culling off already forgets all live records.
            if let Some(gpu) = &mut self.gpu_culling
                && let Some(id) = section.gpu_id.take()
            {
                gpu.records.remove(id);
            }
            if let Some(edge) = edge {
                if self.hold_window_edge(old, delta, section, edge, now, &mut released) {
                    continue;
                }
            } else {
                released.push(section);
            }
            self.lods.forget_previous_mesh(old);
        }
        // Cull records are gone, so the arena can now take the ranges
        // back incrementally. Bound the queue even for repeated teleports.
        if self.lod_handoff().is_some() && released.len() <= 65_536 {
            self.window_reclaim = released;
        } else if !released.is_empty() {
            self.release_meshes(released.into_iter().map(|mesh| *mesh).collect());
        }
        drop(edges);
        self.sections = sections;
        let _restore = crate::spans::guard("window_restore_detail");
        for (column, detail, _) in columns {
            let current = self.window_detail(column);
            self.set_column_detail(column, current, current | detail);
        }
        if tracing {
            for (key, _, _) in moved_entries() {
                self.ray_mark(key);
            }
        }
        for (key, visibility, entities, lights) in special {
            let facts = MeshFacts {
                visibility,
                block_entities: &entities,
                lights: &lights,
                bounds: None,
                empty: false,
            };
            self.set_mesh_facts(key, &facts);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_preview_moves_only_confirmed_slots_and_does_not_overwrite_live_metadata() {
        let first = std::time::Instant::now();
        let cached = Some(WindowFacts {
            visibility: 9,
            uploaded: Some(first),
            cost: (64, 1),
        });
        let steps = [
            WindowStep::Hold,
            WindowStep::Prepared((-2, 2, 3)),
            WindowStep::Move(3), // Live GPU state overrides the cached slot.
            WindowStep::Release,
            WindowStep::Move(4), // Invalidated by an edit.
            WindowStep::Move(5), // Not scanned when movement started.
        ];
        let prepared = [cached, cached, cached, cached, None];
        let live = [
            ((-2, 3, 3), 7, None),
            ((-2, 4, 3), 11, None),
            ((-2, 5, 3), 13, None),
        ];
        let moved: Vec<_> = transfers(&steps, &prepared, &live).collect();
        assert_eq!(
            moved,
            [((-2, 2, 3), 9, Some(first)), live[0], live[1], live[2]]
        );
    }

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
