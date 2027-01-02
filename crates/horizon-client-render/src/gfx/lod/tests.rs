use super::*;
use crate::mesher::TerrainVertex;

#[test]
fn tiles_fade_in_on_their_own_grid() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    // terrain.wgsl's `faded` reads the level and sixty-fourths back.
    let decode = |code: u32| ((code - 1) / 129, (code - 1) % 129);
    assert_eq!(fade_code(None, 0, at(0)), None, "waits for its job");
    assert_eq!(fade_code(Some(start), 3, at(0)).map(decode), Some((3, 1)));
    let mut last = 0;
    for ms in [0, 100, 300, 500, 590] {
        let (level, shown) = decode(fade_code(Some(start), 10, at(ms)).unwrap());
        assert_eq!(level, 10);
        assert!(shown > last && shown < 64, "{shown} at {ms} ms");
        last = shown;
    }
    assert_eq!(fade_code(Some(start), 10, at(600)), Some(0), "whole");
    // Fading out: 65 to 128, then nothing drawn (128) until released.
    let mut last = 64;
    for ms in [0, 100, 300, 500, 590] {
        let (level, out) = decode(fade_out_code(start, 3, at(ms)));
        assert_eq!(level, 3);
        assert!(out > last && out < 128, "{out} at {ms} ms");
        last = out;
    }
    assert_eq!(decode(fade_out_code(start, 3, at(700))), (3, 128));
    // A section's largest code keeps its UV step exact (terrain_uv).
    let w = 129.0f32 + 1.0 / 32768.0;
    assert_eq!(w.fract(), 1.0 / 32768.0);
}

#[test]
fn replaced_and_cancelled_meshes_retire_without_changing_retry_order() {
    let key = |x| TileKey { x, z: 0, level: 0 };
    let mesh = |visibility| SectionMesh {
        visibility,
        ..Default::default()
    };
    let mut pending = Pending::default();
    assert!(
        pending
            .add_retiring(vec![(key(1), mesh(1)), (key(2), mesh(2))], vec![], None)
            .is_empty()
    );
    let retired = pending.add_retiring(
        vec![(key(1), mesh(11)), (key(3), mesh(3))],
        vec![key(2)],
        None,
    );
    assert_eq!(
        retired.iter().map(|m| m.visibility).collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(pending.removed.contains(&key(2)));
    let (retry, waiting) = pending.pop_next().unwrap();
    assert_eq!((retry, waiting.visibility), (key(1), 11));
    // As in upload_lods, put a failed allocation behind the remaining
    // work. A cancelled entry must not end the batch ahead of the retry.
    pending.meshes.insert(retry, waiting);
    pending.order.push_back(retry);
    let mut drained = std::iter::from_fn(|| pending.pop_next()).map(|(k, m)| (k, m.visibility));
    assert_eq!(drained.next(), Some((key(3), 3)));
    assert_eq!(drained.next(), Some((key(1), 11)));
    assert_eq!(drained.next(), None);
    assert!(pending.meshes.is_empty());
}

#[test]
fn joined_jobs_apply_as_if_in_turn() {
    let key = |x| TileKey { x, z: 0, level: 0 };
    let mut pending = Pending::default();
    // The first job meshes 1 and 2 and retires 3 and 4.
    pending.add(
        vec![
            (key(1), SectionMesh::default()),
            (key(2), SectionMesh::default()),
        ],
        vec![key(3), key(4)],
        Some([(0, 0)].into_iter().collect()),
    );
    // The second meshes 3 again and retires 2.
    pending.add(vec![(key(3), SectionMesh::default())], vec![key(2)], None);
    let mut meshes: Vec<_> = pending.meshes.keys().map(|k| k.x).collect();
    meshes.sort_unstable();
    let mut removed: Vec<_> = pending.removed.iter().map(|k| k.x).collect();
    removed.sort_unstable();
    assert_eq!((meshes, removed), (vec![1, 3], vec![2, 4]));
    assert!(pending.cutout.as_ref().is_some_and(|c| c.contains(&(0, 0))));
    // They go up in the order handed over, each once.
    pending.add(vec![(key(1), SectionMesh::default())], vec![], None);
    let order: Vec<_> = pending
        .order
        .iter()
        .filter(|k| pending.meshes.contains_key(k))
        .map(|k| k.x)
        .collect();
    assert_eq!(order, [1, 3]);
}

#[test]
fn large_tile_bounds_include_water_and_do_not_cull_by_origin() {
    let vertex = |pos| TerrainVertex::tiled(pos, [0.0; 2], 0, 0, 0);
    let mesh = SectionMesh {
        solid: vec![vertex([0.0, -64.0, 0.0]), vertex([1024.0, 100.0, 1024.0])],
        translucent: vec![vertex([512.0, 120.0, 512.0])],
        bounds: Some([Vec3::new(0.0, -64.0, 0.0), Vec3::new(1024.0, 120.0, 1024.0)]),
        ..Default::default()
    };
    let bounds = Bounds::mesh(&mesh).unwrap();
    assert_eq!(bounds.min, Vec3::new(0.0, -64.0, 0.0));
    assert_eq!(bounds.max, Vec3::new(1024.0, 120.0, 1024.0));
    let view = Frustum {
        planes: super::super::frustum(
            super::super::world_projection(70.0, 16.0 / 9.0, 8192.0)
                * crate::camera::view_matrix(0.0, 0.0),
        ),
        warp: None,
    };
    // The tile origin is far behind, but its far edge reaches the camera.
    // Negative world origins therefore remain visible.
    assert!(
        bounds
            .visible(DVec3::new(-1000.0, -80.0, -512.0), &view)
            .is_some()
    );
    // Wholly behind the camera: out of view.
    assert!(
        bounds
            .visible(DVec3::new(-512.0, -80.0, -2000.0), &view)
            .is_none()
    );
    assert!(Bounds::mesh(&SectionMesh::default()).is_none());
}

#[test]
fn shadow_casters_stay_within_the_shadow_map_box() {
    use super::super::external::{ShadowView, shadow_box};
    use super::super::pack_uniforms::shadow_culling_at;

    let shadow = horizon_shaders::Shadow {
        distance: 128.0,
        ..horizon_shaders::Shadow::default()
    };
    let camera = DVec3::ZERO;
    let view = ShadowView {
        cull: shadow_culling_at(Vec3::Y, camera, &shadow),
        light: Vec3::Y,
        distance: None,
        unculled: None,
        every_face: false,
        view_casters: false,
        depth_planes: true,
    };
    let cull = ShadowCull {
        light: shadow_box(&view),
        casters: None,
        reach: None,
    };
    let bounds = Bounds {
        min: Vec3::new(0.0, 0.0, 0.0),
        max: Vec3::new(16.0, 16.0, 16.0),
    };
    // A tile inside the ±128 map around the camera casts.
    assert!(bounds.shadow_hits(Vec3::new(40.0, -8.0, -40.0), &cull));
    // A tile whose box straddles the map's edge at x = 128 still meets it.
    assert!(bounds.shadow_hits(Vec3::new(120.0, -8.0, 0.0), &cull));
    // A tile wholly past the map's edge casts nothing.
    assert!(!bounds.shadow_hits(Vec3::new(140.0, -8.0, 0.0), &cull));
    // The pack's shadowDistanceRenderMul reach trims casters further.
    let near = ShadowCull {
        light: shadow_box(&view),
        casters: None,
        reach: Some(64.0),
    };
    assert!(bounds.shadow_hits(Vec3::new(40.0, -8.0, 0.0), &near));
    assert!(!bounds.shadow_hits(Vec3::new(80.0, -8.0, 0.0), &near));
}

type MockTile = Tile<u32>;

fn whole_tile(id: u32, shown: Option<Instant>) -> MockTile {
    Tile {
        mesh: Box::new(id),
        translucent_y: None,
        bounds: Bounds {
            min: Vec3::ZERO,
            max: Vec3::splat(16.0),
        },
        shown,
        dying: None,
        alone: false,
        previous: None,
        cull_slot: id,
    }
}

#[test]
fn maxless_vertical_meshes_at_shared_xz_keep_independent_visibility_and_retirement() {
    let now = Instant::now();
    let shown = now.checked_sub(FADE).unwrap_or(now);
    let mut lods = Tiles::default();
    let tile = TileKey {
        x: 0,
        z: 0,
        level: 0,
    };
    lods.insert(tile, whole_tile(1, Some(shown)));
    for (dy, slot) in [(-640, 2), (640, 3)] {
        lods.vertical.insert(
            DrawKey {
                tile,
                dy,
                incoming: false,
                section: false,
                carried: false,
            },
            whole_tile(slot, Some(shown)),
        );
    }
    assert_eq!(lods.draw_tiles().count(), 3);
    assert_eq!(lods.iter().count(), 1);
    let view = Frustum::boxed(Vec3::splat(-1.0), Vec3::splat(17.0));
    for (dy, slot) in [(0, 1), (-640, 2), (640, 3)] {
        let mut visible = Vec::new();
        lods.visible(
            DVec3::new(0.0, f64::from(dy), 0.0),
            &view,
            now,
            &mut visible,
        );
        assert_eq!(visible.len(), 1);
        assert_eq!(
            visible[0].key,
            DrawKey {
                tile,
                dy,
                incoming: false,
                section: false,
                carried: false,
            }
        );
        assert_eq!(visible[0].origin, [0.0; 3]);
        assert_eq!(lods[&visible[0].key].cull_slot, slot);
    }
    lods.vertical.clear();
    assert_eq!(lods.draw_tiles().count(), 1);
    assert_eq!(lods.get(&tile).unwrap().cull_slot, 1);
}

/// The settled release (`Renderer::release_settled_memory`, #19332): tiles
/// that left give their maps' room back, tiles that stay stay findable.
#[test]
fn shrink_gives_back_the_capacity_tiles_that_left_grew() {
    let start = Instant::now();
    let mut lods = Tiles::default();
    for i in 0..2000u32 {
        lods.insert(
            TileKey {
                x: i as i32,
                z: 0,
                level: 0,
            },
            whole_tile(i, Some(start)),
        );
        lods.insert(
            TileKey {
                x: i as i32,
                z: 0,
                level: 4,
            },
            whole_tile(i, Some(start)),
        );
    }
    for i in 1..2000i32 {
        lods.remove(&TileKey {
            x: i,
            z: 0,
            level: 0,
        });
        lods.remove(&TileKey {
            x: i,
            z: 0,
            level: 4,
        });
    }
    let cleared = lods.heap_bytes();
    lods.shrink_to_fit();
    let shrunk = lods.heap_bytes();
    assert!(
        shrunk * 4 < cleared,
        "removing tiles keeps the maps' capacity ({cleared}), shrinking gives it back ({shrunk})"
    );
    assert!(
        lods.get(&TileKey {
            x: 0,
            z: 0,
            level: 0
        })
        .is_some()
    );
    assert!(
        lods.get(&TileKey {
            x: 0,
            z: 0,
            level: 4
        })
        .is_some()
    );
    assert!(
        lods.get(&TileKey {
            x: 1,
            z: 0,
            level: 0
        })
        .is_none()
    );
}

#[test]
fn tracker_shrink_gives_back_the_capacity_tiles_that_left_grew() {
    let mut tracker = LodTracker::default();
    for i in 0..1000i32 {
        tracker.mark_dying(TileKey {
            x: i,
            z: 0,
            level: 0,
        });
    }
    for i in 1..1000i32 {
        tracker.remove(&TileKey {
            x: i,
            z: 0,
            level: 0,
        });
    }
    let peak = tracker.dying.capacity();
    tracker.shrink_to_fit();
    assert!(
        tracker.dying.capacity() < peak,
        "removing tiles keeps the sets' capacity ({peak}), shrinking gives it back"
    );
    assert_eq!(tracker.dying.len(), 1, "the tile that stayed stays tracked");
}

#[test]
fn cell_walk_matches_individual_mesh_tests_through_replacement_and_removal() {
    let start = Instant::now();
    let now = start + Duration::from_millis(150);
    let mut lods = Tiles::default();
    let key = |x, level| TileKey { x, z: -1, level };
    let edge = key(-1, 0);
    let mut tile = whole_tile(1, Some(start));
    // A stand-in can be wider than its replacement. The replacement
    // extends past the nominal cell too; both share the tile's origin.
    tile.bounds.max = Vec3::new(32.0, 96.0, 24.0);
    tile.previous = Some(Box::new(StandIn {
        mesh: 2,
        translucent_y: None,
        bounds: Bounds {
            min: Vec3::splat(-80.0),
            max: Vec3::splat(192.0),
        },
        since: Some(start),
    }));
    lods.insert(edge, tile);
    lods.insert(key(-8, 0), whole_tile(3, Some(start)));
    lods.insert(key(-2, 1), whole_tile(4, None));
    let mut leaving = whole_tile(5, Some(start));
    leaving.alone = true;
    leaving.dying = Some(start);
    lods.insert(key(-9, 0), leaving);
    lods.insert(key(-10, 0), whole_tile(6, Some(start)));
    lods.insert(key(1, 3), whole_tile(7, Some(start)));

    let check = |lods: &Tiles<u32>, camera: DVec3, view: Frustum| {
        let mut actual = Vec::new();
        lods.visible(camera, &view, now, &mut actual);
        let mut expected = Vec::new();
        for (&k, tile) in lods.iter() {
            let origin = DVec3::from(k.origin().map(f64::from)) - camera;
            let bounds = match &tile.previous {
                Some(old) => old.bounds,
                None => tile.bounds,
            };
            let Some(distance) = bounds.visible(origin, &view) else {
                continue;
            };
            let fade = match tile.dying {
                Some(since) if tile.alone => fade_out_code(since, k.level, now),
                _ => match fade_code(tile.shown, k.level, now) {
                    Some(code) => code,
                    None => continue,
                },
            };
            expected.push((
                distance,
                k,
                origin.as_vec3().to_array(),
                fade,
                tile.previous.is_some() || tile.dying.is_some(),
            ));
        }
        expected.sort_unstable_by_key(|&(d, k, ..)| (d, k));
        actual.sort_unstable_by_key(|v| (v.distance, v.key));
        let got: Vec<_> = actual
            .iter()
            .map(|v| (v.distance, v.key.tile, v.origin, v.fade, v.old))
            .collect();
        assert_eq!(got, expected);
        actual.into_iter().map(|v| v.key.tile).collect::<Vec<_>>()
    };
    // First both touch, then only the mesh that is actually drawn.
    let slice = |x| Frustum::boxed(Vec3::new(x, 90.0, 0.0), Vec3::new(x + 1.0, 92.0, 1.0));
    assert_eq!(check(&lods, DVec3::ZERO, slice(16.0)), [edge]);
    assert_eq!(check(&lods, DVec3::ZERO, slice(17.0)), [edge]);
    let view = Frustum::boxed(Vec3::splat(-100.0), Vec3::splat(100.0));
    for x in [-260.0, -128.25, 0.5, 147.0] {
        check(&lods, DVec3::new(x, 0.0, -64.0), view);
    }
    lods.remove(&edge);
    assert!(check(&lods, DVec3::ZERO, slice(16.0)).is_empty());
}

#[test]
fn maxless_pitch_culls_the_drawn_island_until_the_new_mesh_is_published() {
    let now = Instant::now();
    let key = TileKey {
        x: 0,
        z: 0,
        level: 0,
    };
    let mut tile = whole_tile(2, Some(now));
    tile.bounds = Bounds {
        min: Vec3::new(0., -152., 0.),
        max: Vec3::new(16., -112., 16.),
    };
    tile.previous = Some(Box::new(StandIn {
        mesh: 1,
        translucent_y: None,
        bounds: Bounds {
            min: Vec3::new(0., 320., 0.),
            max: Vec3::new(16., 352., 16.),
        },
        since: Some(now),
    }));
    let mut lods = Tiles::default();
    lods.insert(key, tile);
    let visible = |lods: &Tiles<u32>, pitch| {
        let view = Frustum {
            planes: crate::gfx::frustum(
                crate::gfx::world_projection(70., 16. / 9., 1536.)
                    * crate::camera::view_matrix(0., pitch),
            ),
            warp: None,
        };
        let mut out = Vec::new();
        lods.visible(DVec3::new(8., 128., 8.), &view, now + FADE, &mut out);
        out.len()
    };
    assert_eq!((visible(&lods, -90.), visible(&lods, 90.)), (1, 0));
    lods.get_mut(&key).unwrap().previous = None;
    assert_eq!((visible(&lods, -90.), visible(&lods, 90.)), (0, 1));
}

fn snapshot(lods: &Tiles<u32>) -> FxHashMap<TileKey, MockTile> {
    lods.iter().map(|(&k, t)| (k, t.clone())).collect()
}

fn reference_finish_batch(
    lods: &mut FxHashMap<TileKey, MockTile>,
    removed: &FxHashSet<TileKey>,
    pending_cutout: Option<&FxHashSet<(i32, i32)>>,
    current_cutout: &FxHashSet<(i32, i32)>,
    start: Instant,
) {
    let replaced: FxHashSet<TileKey> = removed
        .iter()
        .copied()
        .filter(|key| lods.contains_key(key))
        .collect();
    let above_replaced = ancestors_of(&replaced);
    let mut kept: FxHashSet<TileKey> = lods
        .iter()
        .filter(|(_, tile)| tile.shown.is_none())
        .map(|(&key, _)| key)
        .collect();
    let cut = pending_cutout.unwrap_or(current_cutout);
    kept.extend(cut.iter().map(|&(x, z)| TileKey { x, z, level: 0 }));
    let above = ancestors_of(&kept);
    let whole = start.checked_sub(FADE).unwrap_or(start);
    for (&key, tile) in lods.iter_mut() {
        if tile.shown.is_none() {
            tile.shown = Some(if overlaps_set(key, &replaced, &above_replaced) {
                start
            } else {
                whole
            });
        }
        if let Some(previous) = &mut tile.previous {
            previous.since.get_or_insert(start);
        }
    }
    for &key in removed {
        let alone = !overlaps_set(key, &kept, &above);
        if let Some(tile) = lods.get_mut(&key)
            && tile.dying.is_none()
        {
            tile.dying = Some(start);
            tile.alone = alone;
        }
    }
}

fn assert_tracker_matches(tracker: &LodTracker, lods: &Tiles<u32>) {
    let dying: FxHashSet<_> = lods
        .iter()
        .filter(|(_, t)| t.dying.is_some())
        .map(|(&k, _)| k)
        .collect();
    let previous: FxHashSet<_> = lods
        .iter()
        .filter(|(_, t)| t.previous.is_some())
        .map(|(&k, _)| k)
        .collect();
    let unshown: FxHashSet<_> = lods
        .iter()
        .filter(|(_, t)| t.shown.is_none())
        .map(|(&k, _)| k)
        .collect();
    assert_eq!(tracker.dying, dying);
    assert_eq!(tracker.previous, previous);
    assert_eq!(tracker.unshown, unshown);
}

#[test]
fn tracker_calm_frame_is_o1_and_expires_only_tracked_fades() {
    let base = Instant::now();
    let whole = base.checked_sub(FADE).unwrap_or(base);
    let mut lods = Tiles::default();
    let mut tracker = LodTracker::default();
    for x in 0..50 {
        for z in 0..50 {
            let key = TileKey { x, z, level: 0 };
            lods.insert(key, whole_tile(0, Some(whole)));
            tracker.record_uploaded(key, true, false);
        }
    }
    assert!(tracker.dying.is_empty());
    assert!(tracker.previous.is_empty());
    assert!(tracker.unshown.is_empty());
    assert_tracker_matches(&tracker, &lods);

    // Calm frame: empty tracking sets return immediately with no allocations.
    let faded = tracker.collect_faded(&lods, base);
    assert!(faded.is_empty());
    assert_eq!(faded.capacity(), 0);
    let expired = tracker.expire_previous(&mut lods, base);
    assert!(expired.is_empty());
    assert_eq!(expired.capacity(), 0);

    // Mark one tile dying and another holding a stand-in previous mesh.
    let dying_key = TileKey {
        x: 3,
        z: 4,
        level: 0,
    };
    let standin_key = TileKey {
        x: 7,
        z: 8,
        level: 0,
    };
    let dying = lods.get_mut(&dying_key).unwrap();
    dying.dying = Some(base);
    dying.alone = true;
    tracker.mark_dying(dying_key);
    let standin = lods.get_mut(&standin_key).unwrap();
    standin.previous = Some(Box::new(StandIn {
        mesh: 42,
        translucent_y: None,
        bounds: standin.bounds,
        since: Some(base),
    }));
    tracker.record_uploaded(standin_key, true, true);
    assert_tracker_matches(&tracker, &lods);

    // Before FADE elapses, neither expires.
    let before = base + FADE - Duration::from_millis(1);
    assert!(tracker.collect_faded(&lods, before).is_empty());
    let still = tracker.expire_previous(&mut lods, before);
    assert!(still.is_empty());
    assert_tracker_matches(&tracker, &lods);

    // At FADE, both expire and tracker returns to empty calm state.
    let after = base + FADE;
    let faded = tracker.collect_faded(&lods, after);
    assert_eq!(faded, vec![dying_key]);
    for key in faded {
        lods.remove(&key);
        tracker.remove(&key);
    }
    let released = tracker.expire_previous(&mut lods, after);
    assert_eq!(released, vec![42]);
    assert!(tracker.dying.is_empty());
    assert!(tracker.previous.is_empty());
    assert!(tracker.unshown.is_empty());
    assert_tracker_matches(&tracker, &lods);
}

#[test]
fn finish_batch_matches_full_scan_for_empty_and_non_empty_removals() {
    let t0 = Instant::now();
    let t1 = t0 + Duration::from_millis(100);
    let t2 = t0 + Duration::from_millis(200);
    let parent = TileKey {
        x: 0,
        z: 0,
        level: 1,
    };
    let child0 = TileKey {
        x: 0,
        z: 0,
        level: 0,
    };
    let child1 = TileKey {
        x: 1,
        z: 0,
        level: 0,
    };
    let distant = TileKey {
        x: 10,
        z: 10,
        level: 1,
    };
    let cutout_tile = TileKey {
        x: -3,
        z: -4,
        level: 0,
    };
    let both_unshown_and_removed = TileKey {
        x: 5,
        z: 5,
        level: 0,
    };

    let mut fast = Tiles::default();
    let mut tracker = LodTracker::default();
    let upload = |lods: &mut Tiles<u32>,
                  tracker: &mut LodTracker,
                  key: TileKey,
                  keep: bool,
                  mesh_id: u32| {
        let (shown, previous) = match lods.remove(&key) {
            Some(old) if old.dying.is_none() => match old.previous {
                Some(prev) => (old.shown, Some(prev)),
                None if keep => (
                    old.shown,
                    Some(Box::new(StandIn {
                        mesh: mesh_id,
                        translucent_y: old.translucent_y,
                        bounds: old.bounds,
                        since: None,
                    })),
                ),
                None => (old.shown, None),
            },
            _ => (None, None),
        };
        tracker.record_uploaded(key, shown.is_some(), previous.is_some());
        lods.insert(
            key,
            Tile {
                previous,
                ..whole_tile(mesh_id, shown)
            },
        );
    };

    // Batch 1: pending.removed is empty (fast path) with unshown tiles + stand-in + large cutout.
    upload(&mut fast, &mut tracker, parent, false, 1);
    upload(&mut fast, &mut tracker, distant, false, 2);
    upload(&mut fast, &mut tracker, cutout_tile, false, 3);
    upload(&mut fast, &mut tracker, parent, true, 10);
    let mut ref_lods = snapshot(&fast);
    assert!(tracker.waiting_for_batch(&fast));

    let empty_removed = FxHashSet::default();
    let cutout_a: FxHashSet<(i32, i32)> = [(-3, -4), (0, 1)].into_iter().collect();
    let current_cutout = FxHashSet::default();
    tracker.finish_batch(
        &mut fast,
        empty_removed.clone(),
        Some(&cutout_a),
        &current_cutout,
        t0,
    );
    reference_finish_batch(
        &mut ref_lods,
        &empty_removed,
        Some(&cutout_a),
        &current_cutout,
        t0,
    );
    assert_eq!(snapshot(&fast), ref_lods);
    assert_tracker_matches(&tracker, &fast);
    assert!(!tracker.waiting_for_batch(&fast));
    // Empty removal shows new tiles whole immediately and arms stand-ins.
    let whole_t0 = t0.checked_sub(FADE).unwrap_or(t0);
    assert_eq!(fast[&parent.into()].shown, Some(whole_t0));
    let previous = fast[&parent.into()].previous.as_ref().unwrap();
    assert_eq!((previous.mesh, previous.since), (10, Some(t0)));

    // Batch 2: non-empty removed covering:
    // - `parent` replaced by finer `child0` & `child1` (over_replaced=true, alone=false)
    // - `distant` removed with nothing replacing it (alone=true)
    // - `cutout_tile` removed under near-chunk cutout (alone=false)
    // - `both_unshown_and_removed` uploaded then removed in the same batch
    // - absent key not in `lods`
    upload(&mut fast, &mut tracker, child0, false, 20);
    upload(&mut fast, &mut tracker, child1, false, 21);
    upload(&mut fast, &mut tracker, both_unshown_and_removed, false, 22);
    let mut ref_lods = snapshot(&fast);
    let removed: FxHashSet<TileKey> = [
        parent,
        distant,
        cutout_tile,
        both_unshown_and_removed,
        TileKey {
            x: 99,
            z: 99,
            level: 2,
        },
    ]
    .into_iter()
    .collect();
    tracker.finish_batch(&mut fast, removed.clone(), None, &cutout_a, t1);
    reference_finish_batch(&mut ref_lods, &removed, None, &cutout_a, t1);
    assert_eq!(snapshot(&fast), ref_lods);
    assert_tracker_matches(&tracker, &fast);
    assert_eq!(
        fast[&child0.into()].shown,
        Some(t1),
        "fades in over replaced parent"
    );
    assert_eq!(fast[&parent.into()].dying, Some(t1));
    assert!(!fast[&parent.into()].alone, "replaced by child0/child1");
    assert_eq!(fast[&distant.into()].dying, Some(t1));
    assert!(
        fast[&distant.into()].alone,
        "out of range with no replacement"
    );
    assert_eq!(fast[&cutout_tile.into()].dying, Some(t1));
    assert!(!fast[&cutout_tile.into()].alone, "covered by cutout column");
    assert_eq!(fast[&both_unshown_and_removed.into()].shown, Some(t1));
    assert_eq!(fast[&both_unshown_and_removed.into()].dying, Some(t1));
    assert!(!fast[&both_unshown_and_removed.into()].alone);

    // Batch 3: re-removing already-dying keys must not overwrite dying timestamps.
    let mut ref_lods = snapshot(&fast);
    tracker.finish_batch(&mut fast, removed.clone(), None, &cutout_a, t2);
    reference_finish_batch(&mut ref_lods, &removed, None, &cutout_a, t2);
    assert_eq!(snapshot(&fast), ref_lods);
    assert_tracker_matches(&tracker, &fast);
    assert_eq!(fast[&distant.into()].dying, Some(t1));
}

#[test]
fn taken_columns_matches_linear_scan_across_levels_and_signs() {
    let current: FxHashSet<(i32, i32)> = [(-2, -2), (0, 0), (1, 1)].into_iter().collect();
    let cutout: FxHashSet<(i32, i32)> = [(-5, -3), (-2, -2), (0, 0), (3, -1), (4, 5)]
        .into_iter()
        .collect();
    let taken = TakenColumns::new(Some(&cutout), &current);
    let naive_list: Vec<_> = cutout
        .iter()
        .filter(|c| !current.contains(c))
        .copied()
        .collect();

    for level in 0..=4u8 {
        for x in -8..=8 {
            for z in -8..=8 {
                let key = TileKey { x, z, level };
                let [ox, _, oz] = key.origin();
                let size = key.size();
                let expected = naive_list.iter().any(|&(cx, cz)| {
                    (ox..ox + size).contains(&(cx * 16)) && (oz..oz + size).contains(&(cz * 16))
                });
                assert_eq!(
                    taken.overlaps(key, Some(&cutout), &current),
                    expected,
                    "mismatch for {key:?}"
                );
            }
        }
    }
    let empty = TakenColumns::new(None, &current);
    assert!(!empty.overlaps(
        TileKey {
            x: 0,
            z: 0,
            level: 0,
        },
        None,
        &current,
    ));
}

#[test]
fn tracker_reports_fading_until_dying_and_previous_drain() {
    let mut lods: Tiles<u32> = Tiles::default();
    let mut tracker = LodTracker::default();
    let key = TileKey {
        x: 1,
        z: 2,
        level: 1,
    };
    let t0 = Instant::now();
    let empty = FxHashSet::default();
    assert!(!tracker.has_fading());

    let mut tile = whole_tile(1, Some(t0));
    tile.previous = Some(Box::new(StandIn {
        mesh: 0,
        translucent_y: None,
        bounds: tile.bounds,
        since: Some(t0),
    }));
    lods.insert(key, tile);
    tracker.record_uploaded(key, true, true);
    assert!(tracker.has_fading(), "previous mesh is still fading");

    let expired = tracker.expire_previous(&mut lods, t0 + FADE);
    assert_eq!(expired, [0]);
    assert!(!tracker.has_fading());

    tracker.finish_batch(&mut lods, [key].into_iter().collect(), None, &empty, t0);
    assert!(tracker.has_fading(), "removed tile is still dying");

    for faded in tracker.collect_faded(&lods, t0 + FADE) {
        tracker.remove(&faded);
        lods.remove(&faded);
    }
    assert!(!tracker.has_fading());
}
