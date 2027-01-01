use super::*;
#[test]
fn cached_mesh_tracks_geometry_but_not_subcell_motion_or_color() {
    let texture = (8, 8, (0..64).map(|i| i % 3 != 0).collect());
    let mut input = Input {
        texture: &texture,
        uv: [0.5; 2],
        camera: glam::DVec3::new(1.0, 100.0, 1.0),
        height: CLOUD_HEIGHT,
        time: 0,
        partial_tick: 0.0,
        range: 2,
        fast: false,
        color: [1.0; 4],
    };
    let mut mesh = Mesh::default();
    assert!(mesh.prepare(&input).0);
    let vertices = bytemuck::cast_slice::<_, u8>(&mesh.vertices).to_vec();
    let pointer = mesh.vertices.as_ptr();
    for tick in 0..100 {
        input.time = tick;
        input.partial_tick = 0.5;
        input.camera.x = 2.0;
        input.camera.y = 101.0;
        input.color = [0.8, 0.7, 0.6, 0.5];
        let (rebuilt, uniform) = mesh.prepare(&input);
        assert!(!rebuilt);
        assert_eq!(mesh.vertices.as_ptr(), pointer);
        assert_eq!(bytemuck::cast_slice::<_, u8>(&mesh.vertices), vertices);
        assert_eq!(
            uniform.offset[1],
            (f64::from(192.33_f32) - input.camera.y) as f32
        );
        assert_eq!(
            uniform.colors[1],
            [0.8 * 0.7, 0.7 * 0.7, 0.6 * 0.7, 0.5].map(|v| (v * 255.0) as u8 as f32 / 255.0)
        );
        for color in uniform.colors {
            assert_eq!(color[3], 127.0 / 255.0);
        }
    }
    // One block into the second snap cell: every case below moves the snapped origin, or
    // another part of the key, so each one rebuilds.
    let far_cell = SNAP_CELLS as f64 * 12.0 + 1.0;
    for (x, y, z, range, fast) in [
        (far_cell, 101.0, 1.0, 2, false),
        (far_cell, 101.0, -5.0, 2, false),
        (far_cell, f64::from(CLOUD_HEIGHT), -5.0, 2, false),
        (far_cell, 196.34, -5.0, 2, false),
        (far_cell, 196.34, -5.0, 3, false),
        (far_cell, 196.34, -5.0, 3, true),
    ] {
        input.camera = glam::DVec3::new(x, y, z);
        input.range = range;
        input.fast = fast;
        assert!(mesh.prepare(&input).0);
        let mut fresh = Mesh::default();
        fresh.prepare(&input);
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&mesh.vertices),
            bytemuck::cast_slice::<_, u8>(&fresh.vertices)
        );
        assert!(!mesh.prepare(&input).0);
    }
    // Drift alone crosses the snapped origin, even with a stationary camera.
    input.camera = glam::DVec3::new(1.0, 101.0, 1.0);
    input.time = 0;
    input.partial_tick = 0.0;
    assert!(mesh.prepare(&input).0);
    assert!(!mesh.prepare(&input).0);
    // 400 ticks of drift move the clouds 12 blocks: one whole snap cell.
    input.time = SNAP_CELLS * 400;
    assert!(mesh.prepare(&input).0);
    // Resource reload constructs a new renderer and cache, including empty packs.
    let mut reloaded = Mesh::default();
    let empty = (1, 1, vec![false]);
    input.texture = &empty;
    assert!(reloaded.prepare(&input).0);
    assert!(reloaded.vertices.is_empty());
    assert!(!reloaded.prepare(&input).0);
}

/// A range past `SHARED_CELLS` rebuilds, its cells shared among threads, the very mesh one
/// thread builds, for a texture whose sides are powers of two and one whose aren't, fast and
/// fancy, from below the layer and from inside it (the inward faces).
#[test]
fn a_shared_rebuild_is_the_serial_one() {
    let square = (8, 8, (0..64).map(|i| i % 3 != 0).collect());
    let odd = (6, 5, (0..30).map(|i| i % 4 != 1).collect());
    for texture in [&square, &odd] {
        for fast in [false, true] {
            for y in [100.0, 194.0] {
                let input = Input {
                    texture,
                    uv: [0.5; 2],
                    camera: glam::DVec3::new(30.0, y, -17.0),
                    height: CLOUD_HEIGHT,
                    time: 0,
                    partial_tick: 0.0,
                    range: 64,
                    fast,
                    color: [1.0; 4],
                };
                let mut serial = Mesh::default();
                assert!(serial.prepare(&input).0);
                assert!(serial.cells.len() >= SHARED_CELLS);
                let mut shared = Mesh::default();
                let rebuilt = crate::par::with_test_pool(crate::par::FOUR_THREADS, || {
                    shared.prepare(&input).0
                });
                assert!(rebuilt);
                assert_eq!(
                    bytemuck::cast_slice::<_, u8>(&shared.vertices),
                    bytemuck::cast_slice::<_, u8>(&serial.vertices),
                    "{}x{} texture, fast {fast}, camera at y {y}",
                    texture.0,
                    texture.1
                );
            }
        }
    }
}

#[test]
fn a_snap_cell_of_motion_keeps_the_mesh_at_the_same_world_cells() {
    let texture = (8, 8, (0..64).map(|i| i % 3 != 0).collect());
    let mut input = Input {
        texture: &texture,
        uv: [0.5; 2],
        camera: glam::DVec3::new(1.0, 100.0, 1.0),
        height: CLOUD_HEIGHT,
        time: 0,
        partial_tick: 0.0,
        range: 2,
        fast: false,
        color: [1.0; 4],
    };
    // One snap cell, in blocks.
    let cell = SNAP_CELLS as f64 * 12.0;
    let mut mesh = Mesh::default();
    let (rebuilt, uniform) = mesh.prepare(&input);
    assert!(rebuilt);
    // The shader draws a vertex at `camera + position + offset`, so the world cells the
    // cloud covers are `camera` plus this: the same ones anywhere inside a snap cell.
    assert_eq!(input.camera.x as f32 + uniform.offset[0], 0.0);
    for x in [1.5, cell * 0.15, cell * 0.5, cell * 0.75, cell - 1.5] {
        input.camera.x = x;
        let (rebuilt, uniform) = mesh.prepare(&input);
        assert!(!rebuilt, "rebuilt at {x}");
        assert_eq!(input.camera.x as f32 + uniform.offset[0], 0.0);
        // The trailing origin still covers the whole range past the camera.
        let far = mesh
            .vertices
            .iter()
            .map(|v| v.pos[0] + uniform.offset[0])
            .fold(f32::MIN, f32::max);
        assert!(far >= 32.0, "clouds end {far} blocks ahead at {x}");
    }
    // The next snap cell takes the origin with it.
    input.camera.x = cell;
    let (rebuilt, uniform) = mesh.prepare(&input);
    assert!(rebuilt);
    assert_eq!(input.camera.x as f32 + uniform.offset[0], cell as f32);
}

#[test]
fn only_inside_the_layer_does_the_mesh_follow_the_camera_between_snap_cells() {
    let texture = (8, 8, (0..64).map(|i| i % 3 != 0).collect());
    let mut input = Input {
        texture: &texture,
        uv: [0.5; 2],
        camera: glam::DVec3::new(1.0, 101.0, 1.0),
        height: CLOUD_HEIGHT,
        time: 0,
        partial_tick: 0.0,
        range: 2,
        fast: false,
        color: [1.0; 4],
    };
    let mut mesh = Mesh::default();
    assert!(mesh.prepare(&input).0);
    // Below the layer, cells crossed inside one snap cell change nothing visible.
    for (x, z) in [(11.9, 11.9), (24.0, 12.0), (35.5, 23.9)] {
        input.camera.x = x;
        input.camera.z = z;
        assert!(
            !mesh.prepare(&input).0,
            "rebuilt at {x},{z} below the layer"
        );
    }
    // Inside it, the inward faces around the camera do move with its own cell.
    input.camera.y = 194.0;
    assert!(mesh.prepare(&input).0);
    input.camera.x = 12.0;
    assert!(mesh.prepare(&input).0);
    input.camera.y = 101.0;
    assert!(mesh.prepare(&input).0);
}

#[test]
fn settings_and_packed_alpha_gate_clouds() {
    for mode in ["false", "fast", "true"] {
        assert_eq!(visible(mode, 1.0), mode != "false");
        assert!(!visible(mode, 0.0));
        assert!(!visible(mode, 0.5 / 255.0));
    }
    assert!(visible("fast", 1.0 / 255.0));
}

#[test]
fn fast_cells_are_flat_at_the_bottom_and_visible_from_both_sides() {
    for bottom in [-10.0, 0.0, 10.0] {
        let [down, up] = flat_cell(-3.0, 7.0, bottom);
        assert_eq!(
            down,
            [
                [9.0, bottom, 7.0],
                [9.0, bottom, 19.0],
                [-3.0, bottom, 19.0],
                [-3.0, bottom, 7.0],
            ]
        );
        assert_eq!(up, [down[3], down[2], down[1], down[0]]);
        for (quad, sign) in [(down, -1.0), (up, 1.0)] {
            let [a, b, c] = [quad[0], quad[1], quad[2]].map(glam::Vec3::from_array);
            assert!((b - a).cross(c - a).y * sign > 0.0);
        }
    }
}

#[test]
fn cells_are_nearest_first_and_unique() {
    let cells: Vec<_> = cells(2).collect();
    assert_eq!(cells[0], (0, 0));
    assert_eq!(cells.len(), 13);
    assert!(
        cells
            .windows(2)
            .all(|w| w[0].0.abs() + w[0].1.abs() <= w[1].0.abs() + w[1].1.abs())
    );
    assert_eq!(
        cells.iter().collect::<std::collections::HashSet<_>>().len(),
        cells.len()
    );
}
#[test]
fn only_camera_facing_exterior_faces() {
    assert_eq!(face_mask(2, 2, 10.0, [true; 4]), 1 | 4 | 16);
    assert_eq!(face_mask(-2, -2, -5.0, [true; 4]), 2 | 8 | 32);
    assert_eq!(face_mask(2, 2, 0.0, [false; 4]), 3);
}
#[test]
fn cloud_distance_sets_the_radius() {
    assert_eq!(radius_cells(2), 3);
    assert_eq!(radius_cells(12), 16);
    assert_eq!(radius_cells(128), 171);
}
#[test]
fn connected_cells_have_no_exterior_walls() {
    assert_eq!(face_mask(2, 2, 10.0, [false; 4]), 1);
}
#[test]
fn nearby_cells_keep_inward_faces_for_camera_inside_clouds() {
    assert_eq!(face_mask(0, 0, 0.0, [false; 4]), 3 | (63 << 6));
}

#[test]
fn maxless_snapped_cloud_walls_cover_every_camera_cell_above_and_below() {
    for z in -2..SUBCELLS as i32 + 2 {
        for x in -2..SUBCELLS as i32 + 2 {
            for (view, bottom) in [(ABOVE, -5.), (BELOW, 1.)] {
                let mut required = 0;
                for cz in 0..SUBCELLS as i32 {
                    for cx in 0..SUBCELLS as i32 {
                        required |= face_mask(x - cx, z - cz, bottom, [true; 4]) & 0x3c;
                    }
                }
                let mut quads = Vec::new();
                emit_deck_cell(&DECK_VIEWS, &mut quads, x as i16, z as i16, 0x3c);
                let mut actual = 0;
                for face in quads {
                    if face.shape & (1 << (14 + view)) != 0 {
                        continue;
                    }
                    for dir in 2..6 {
                        if face.shape & 0x3fff == deck_shapes()[dir] {
                            actual |= 1 << dir;
                        }
                    }
                }
                assert_eq!(actual, required, "view {view} cell {x} {z}");
            }
        }
    }
}

#[test]
fn maxless_classic_clouds_follow_the_eye_without_uploading_the_outer_rings() {
    let line = (
        16,
        16,
        (0..256)
            .map(|i| i % 16 == 8 && (8..=10).contains(&(i / 16)))
            .collect(),
    );
    let mixed = (
        16,
        16,
        (0..256).map(|i| (i * 7 + i / 16 * 3) % 5 < 3).collect(),
    );
    for texture in [line, mixed] {
        let mut mesh = Mesh::default();
        let mut input = Input {
            texture: &texture,
            uv: [0.5; 2],
            camera: glam::DVec3::ZERO,
            height: CLOUD_HEIGHT,
            time: 0,
            partial_tick: 0.,
            range: 20,
            fast: false,
            color: [1.; 4],
        };
        let mut first = true;
        for cz in 0..4 {
            for cx in 0..4 {
                let occupied = |x: i32, z: i32| {
                    texture.2
                        [((z + cz + 8).rem_euclid(16) * 16 + (x + cx + 8).rem_euclid(16)) as usize]
                };
                for dy in [-0.1, 0., 2., 4., 4.1, 6., -2.] {
                    input.camera = glam::DVec3::new(
                        102. + 12. * f64::from(cx),
                        f64::from(CLOUD_HEIGHT) + dy,
                        102. + 12. * f64::from(cz) - 3.96,
                    );
                    let (rebuilt, uniform) = mesh.prepare_decks(&input, Some(DeckOrder::Classic));
                    assert_eq!(rebuilt, first);
                    first = false;
                    let old = mesh.deck_faces.clone();
                    let changed = mesh.order_near_deck(&uniform, rebuilt);
                    assert_eq!(mesh.order_near_deck(&uniform, false), 0);
                    assert!(changed < old.len());
                    assert_eq!(
                        bytemuck::cast_slice::<_, u8>(&old[changed..]),
                        bytemuck::cast_slice::<_, u8>(&mesh.deck_faces[changed..])
                    );
                    assert_eq!(mesh.quad_count() as usize, mesh.deck_faces.len());
                    assert_eq!(mesh.tiles().len(), 1);
                    let shown = mesh
                        .deck_faces
                        .iter()
                        .filter(|f| (f.shape >> 14) & uniform.offset[3] as u32 == 0);
                    if !(-0.5..=4.5).contains(&dy) {
                        assert!(
                            shown
                                .into_iter()
                                .all(|f| !deck_shapes()[6..].contains(&(f.shape & 0x3fff)))
                        );
                        continue;
                    }
                    // Build independently in camera coordinates from raw texture occupancy.
                    let mut expected = vec![];
                    for (x, z) in cells(8).take_while(|(x, z)| x.abs() + z.abs() <= 8) {
                        if !occupied(x, z) {
                            continue;
                        }
                        let empty = [
                            !occupied(x, z - 1),
                            !occupied(x, z + 1),
                            !occupied(x - 1, z),
                            !occupied(x + 1, z),
                        ];
                        for (dir, inward) in faces(face_mask(x, z, -dy as f32, empty)) {
                            let shape = deck_shapes()[dir as usize + usize::from(inward) * 6];
                            expected.push(([x + cx, z + cz], shape));
                        }
                    }
                    let actual: Vec<_> = shown
                        .map(|f| (f.cell.map(i32::from), f.shape & 0x3fff))
                        .take_while(|([x, z], _)| (*x - cx).abs() + (*z - cz).abs() <= 8)
                        .collect();
                    assert_eq!(actual, expected, "cell {cx},{cz} height {dy}");
                }
            }
        }
        assert!(mesh.prepare_decks(&input, Some(DeckOrder::Sectors)).0);
        assert_eq!(mesh.deck_faces.len(), mesh.quad_count() as usize * 2);
    }
}

#[test]
fn maxless_clouds_keep_exact_classic_and_sector_face_order_across_decks() {
    use crate::mesher::Vertex;

    // Decode the instance attributes and six quad indices exactly as the
    // vertex shaders do. Recover the face normal from winding to compare the
    // entire ordinary Vertex, including inward faces with reversed corners.
    fn expand(face: DeckFace, uv: [f32; 2]) -> [Vertex; 4] {
        let positions: [glam::Vec3; 4] = std::array::from_fn(|corner| {
            let edges = face.shape >> corner;
            glam::Vec3::new(
                f32::from(face.cell[0]) * 12.0 + (edges & 1) as f32 * 12.0,
                ((edges >> 4) & 1) as f32 * 4.0,
                f32::from(face.cell[1]) * 12.0 + ((edges >> 8) & 1) as f32 * 12.0,
            )
        });
        let [a, b, c, _] = positions;
        let [nx, ny, nz] = (b - a).cross(c - a).to_array().map(|n| {
            if n > 0.0 {
                127
            } else if n < 0.0 {
                -127
            } else {
                0
            }
        });
        positions.map(|p| Vertex {
            pos: p.to_array(),
            uv,
            color: u32::MAX,
            layer: 4,
            light: (face.shape >> 12) & 3,
            normal: [nx, ny, nz, 0],
            glint_uv: [0.0; 2],
        })
    }

    fn selected(mesh: &Mesh, view: u32, sectors: bool, uv: [f32; 2]) -> Vec<u8> {
        let mut out = Vec::new();
        if mesh.compact() {
            let (canonical, tiled) = mesh.deck_faces.split_at(mesh.quad_count() as usize);
            let corners: &[usize] = if sectors {
                &[0, 1, 2, 0, 2, 3]
            } else {
                &[0, 1, 2, 3]
            };
            for &face in if sectors { tiled } else { canonical } {
                if (face.shape >> 14) & view == 0 {
                    let vertices = expand(face, uv);
                    out.extend(corners.iter().map(|&i| vertices[i]));
                }
            }
        } else if sectors {
            out.extend(mesh.tile_indices.iter().map(|&i| mesh.vertices[i as usize]));
        } else {
            out.extend_from_slice(&mesh.vertices);
        }
        bytemuck::cast_slice(&out).to_vec()
    }

    fn check_compact_tiles(mesh: &Mesh, uv: [f32; 2]) {
        assert_eq!(std::mem::size_of::<DeckFace>(), 8);
        assert!(mesh.vertices.is_empty() && mesh.tile_indices.is_empty());
        let (canonical, tiled) = mesh.deck_faces.split_at(mesh.quad_count() as usize);
        assert_eq!(canonical.len(), tiled.len());
        let mut covered = 0;
        for tile in mesh.tiles() {
            assert_eq!(tile.first_index as usize, covered * 6);
            let end = covered + tile.index_count as usize / 6;
            let mut lo = [f32::INFINITY; 2];
            let mut hi = [f32::NEG_INFINITY; 2];
            for &face in &tiled[covered..end] {
                for vertex in expand(face, uv) {
                    let [x, _, z] = vertex.pos;
                    lo = [lo[0].min(x), lo[1].min(z)];
                    hi = [hi[0].max(x), hi[1].max(z)];
                }
            }
            assert_eq!(lo, [tile.min_x, tile.min_z]);
            assert_eq!(hi, [tile.max_x, tile.max_z]);
            covered = end;
        }
        assert_eq!(covered, tiled.len());
    }

    for texture in [
        (8, 8, (0..64).map(|i| i % 3 != 0).collect()),
        (7, 9, (0..63).map(|i| (i * 31) % 11 < 6).collect()),
        (5, 5, vec![true; 25]),
        (8, 8, vec![false; 64]),
    ] {
        let mut decks = Mesh::default();
        let mut reference = Mesh::default();
        let mut input = Input {
            texture: &texture,
            uv: [0.13, 0.84],
            camera: glam::DVec3::ZERO,
            height: CLOUD_HEIGHT,
            time: 0,
            partial_tick: 0.0,
            range: 2,
            fast: false,
            color: [0.4, 0.5, 0.7, 0.9],
        };
        let mut seen = 0u32;
        for z in 0..SUBCELLS {
            for x in 0..SUBCELLS {
                input.camera.x = 1.0 + x as f64 * 12.0;
                input.camera.z = -2.0 + z as f64 * 12.0;
                for dy in [-0.001, 0.0, 2.0, 4.0, 4.001, 127.0, -127.0] {
                    input.camera.y = f64::from(input.height) + dy;
                    let (changed, actual) = decks.prepare_decks(&input, Some(DeckOrder::Sectors));
                    assert_eq!(changed, seen == 0);
                    let (_, expected) = reference.prepare(&input);
                    assert_eq!(actual.offset(), expected.offset());
                    assert_eq!(actual.colors, expected.colors);
                    assert_eq!(actual.uv[..2], input.uv);
                    if changed {
                        check_compact_tiles(&decks, input.uv);
                    }
                    let view = actual.offset[3] as u32;
                    assert!(view.is_power_of_two());
                    seen |= view;
                    for sectors in [false, true] {
                        assert!(
                            selected(&decks, view, sectors, input.uv)
                                == selected(&reference, 0, sectors, input.uv),
                            "x {x} z {z} dy {dy} sectors {sectors}"
                        );
                    }
                }
            }
        }
        assert_eq!(seen, ALL_VIEWS);
        // Another snap, including a wrapped texel on an odd-sized texture.
        input.camera.x -= 47.0;
        input.camera.z += 65.0;
        let (_, shifted) = decks.prepare_decks(&input, Some(DeckOrder::Sectors));
        reference.prepare(&input);
        check_compact_tiles(&decks, input.uv);
        for sectors in [false, true] {
            assert!(
                selected(&decks, shifted.offset[3] as u32, sectors, input.uv)
                    == selected(&reference, 0, sectors, input.uv)
            );
        }
        // Moving into a pack or a regular world must untag every vertex.
        assert!(decks.prepare(&input).0);
        assert!(decks.vertices.iter().all(|v| v.layer == 4));
        assert!(decks.deck_faces.is_empty());
        input.fast = true;
        assert!(decks.prepare_decks(&input, Some(DeckOrder::Sectors)).0);
        input.camera.y += 256.0;
        let (changed, uniform) = decks.prepare(&input);
        assert!(!changed);
        assert_eq!(uniform.offset[3], 0.0);
    }
}

#[test]
fn optimized_prepare_matches_reference_for_pow2_and_non_pow2_textures() {
    fn reference_vertices(input: &Input<'_>) -> Vec<crate::mesher::Vertex> {
        let (key, uniform) = input.state();
        let (w, h, tex_cells) = input.texture;
        let (w_i64, h_i64) = (i64::from(*w), i64::from(*h));
        let filled = |cx: i64, cz: i64| {
            tex_cells[(cz.rem_euclid(h_i64) * w_i64 + cx.rem_euclid(w_i64)) as usize]
        };
        let bottom = uniform.offset[1];
        let mut out = Vec::new();
        for (dx, dz) in cells(key.radius) {
            let (cx, cz) = (key.cell_x + i64::from(dx), key.cell_z + i64::from(dz));
            if !filled(cx, cz) {
                continue;
            }
            let (x0, z0) = (dx as f32 * 12.0, dz as f32 * 12.0);
            if input.fast {
                emit_flat_cell(&mut out, x0, z0, input.uv);
                continue;
            }
            let empty = [
                !filled(cx, cz - 1),
                !filled(cx, cz + 1),
                !filled(cx - 1, cz),
                !filled(cx + 1, cz),
            ];
            let mut mask = face_mask(dx - key.sub_x, dz - key.sub_z, bottom, empty);
            if !(key.top && key.bottom) {
                // The opposite corner supplies the remaining two directions.
                let last = SUBCELLS as i32 - 1;
                mask |= face_mask(dx - last, dz - last, bottom, empty) & 0x3c;
            }
            for (d, inside) in faces(mask) {
                let x1 = x0 + 12.0;
                let z1 = z0 + 12.0;
                let (p, shade, normal) = match d {
                    0 => (
                        [[x1, 0.0, z0], [x1, 0.0, z1], [x0, 0.0, z1], [x0, 0.0, z0]],
                        1,
                        [0, -127, 0, 0],
                    ),
                    1 => (
                        [[x0, 4.0, z0], [x0, 4.0, z1], [x1, 4.0, z1], [x1, 4.0, z0]],
                        0,
                        [0, 127, 0, 0],
                    ),
                    2 => (
                        [[x0, 0.0, z0], [x0, 4.0, z0], [x1, 4.0, z0], [x1, 0.0, z0]],
                        2,
                        [0, 0, -127, 0],
                    ),
                    3 => (
                        [[x1, 0.0, z1], [x1, 4.0, z1], [x0, 4.0, z1], [x0, 0.0, z1]],
                        2,
                        [0, 0, 127, 0],
                    ),
                    4 => (
                        [[x0, 0.0, z1], [x0, 4.0, z1], [x0, 4.0, z0], [x0, 0.0, z0]],
                        3,
                        [-127, 0, 0, 0],
                    ),
                    _ => (
                        [[x1, 0.0, z0], [x1, 4.0, z0], [x1, 4.0, z1], [x1, 0.0, z1]],
                        3,
                        [127, 0, 0, 0],
                    ),
                };
                if inside {
                    push_quad(
                        &mut out,
                        [p[3], p[2], p[1], p[0]],
                        shade,
                        normal.map(|c| -c),
                        input.uv,
                    );
                } else {
                    push_quad(&mut out, p, shade, normal, input.uv);
                }
            }
        }
        out
    }

    let pow2 = (
        16u32,
        16u32,
        (0..256).map(|i| (i * 13 + i / 16 * 7) % 5 < 3).collect(),
    );
    let non_pow2 = (
        7u32,
        11u32,
        (0..77).map(|i| (i * 5 + i / 7 * 3) % 4 != 0).collect(),
    );
    for texture in [&pow2, &non_pow2] {
        let mut mesh = Mesh::default();
        for fast in [false, true] {
            for y in [100.0, 194.0, 250.0] {
                for (x, z) in [(-123.4, 57.8), (245.1, -310.7)] {
                    let input = Input {
                        texture,
                        uv: [0.25, 0.75],
                        camera: glam::DVec3::new(x, y, z),
                        height: CLOUD_HEIGHT,
                        time: 1234,
                        partial_tick: 0.4,
                        range: 4,
                        fast,
                        color: [1.0; 4],
                    };
                    mesh.prepare(&input);
                    let expected = reference_vertices(&input);
                    assert_eq!(
                        bytemuck::cast_slice::<_, u8>(&mesh.vertices),
                        bytemuck::cast_slice::<_, u8>(&expected),
                        "mismatch for {}x{} fast={fast} pos=({x},{y},{z})",
                        texture.0,
                        texture.1
                    );
                }
            }
        }
    }
}

#[test]
fn fast_clouds_skip_vertical_rebuilds_and_shrink_excess_capacity() {
    let texture = (16, 16, (0..256).map(|i| i % 2 == 0).collect());
    let mut input = Input {
        texture: &texture,
        uv: [0.5; 2],
        camera: glam::DVec3::new(1.0, 100.0, 1.0),
        height: CLOUD_HEIGHT,
        time: 0,
        partial_tick: 0.0,
        range: 32,
        fast: true,
        color: [1.0; 4],
    };
    let mut mesh = Mesh::default();
    assert!(mesh.prepare(&input).0);
    let big_cap = mesh.vertices.capacity();
    assert!(big_cap > 4096);
    // The flat plane also moves with the sampled layer without changing its quads.
    input.height = -12.25;
    for y in [-13.0, -12.25, -10.0, -8.25, 250.0] {
        input.camera.y = y;
        let (rebuilt, uniform) = mesh.prepare(&input);
        assert!(!rebuilt, "fast clouds rebuilt at y={y}");
        assert_eq!(uniform.offset[1], (-12.25 - y) as f32);
    }
    // Shrinking cloud range releases excess vertex buffer capacity.
    input.range = 2;
    assert!(mesh.prepare(&input).0);
    assert!(mesh.vertices.capacity() < big_cap / 2);
}

#[test]
fn spatial_tiles_cover_every_quad_once_with_tight_bounds() {
    let texture = (
        16,
        16,
        (0..256).map(|i| (i * 7 + i / 16 * 3) % 4 != 0).collect(),
    );
    let input = Input {
        texture: &texture,
        uv: [0.5; 2],
        camera: glam::DVec3::new(17.5, 100.0, -42.25),
        height: CLOUD_HEIGHT,
        time: 100,
        partial_tick: 0.25,
        range: 8,
        fast: false,
        color: [1.0; 4],
    };
    let mut mesh = Mesh::default();
    assert!(mesh.prepare(&input).0);
    let quads = mesh.vertices.len() / 4;
    assert!(quads > 0);
    assert_eq!(mesh.tile_indices.len(), quads * 6);
    let mut seen = vec![false; quads];
    let mut total_indices = 0u32;
    for tile in mesh.tiles() {
        assert_eq!(tile.first_index, total_indices);
        assert!(tile.index_count > 0 && tile.index_count % 6 == 0);
        total_indices += tile.index_count;
        let slice = &mesh.tile_indices
            [tile.first_index as usize..(tile.first_index + tile.index_count) as usize];
        for tri in slice.as_chunks::<6>().0 {
            let b = tri[0];
            assert_eq!(b % 4, 0);
            assert_eq!(tri, &[b, b + 1, b + 2, b, b + 2, b + 3]);
            let q = (b / 4) as usize;
            assert!(!seen[q], "quad {q} emitted twice");
            seen[q] = true;
            for v in &mesh.vertices[q * 4..q * 4 + 4] {
                assert!(v.pos[0] >= tile.min_x && v.pos[0] <= tile.max_x);
                assert!(v.pos[2] >= tile.min_z && v.pos[2] <= tile.max_z);
            }
        }
    }
    assert_eq!(total_indices as usize, quads * 6);
    assert!(seen.into_iter().all(|s| s));
}

#[test]
fn cloud_layer_follows_input_height() {
    let texture = (8, 8, (0..64).map(|i| i % 3 != 0).collect());
    let mut input = Input {
        texture: &texture,
        uv: [0.5; 2],
        camera: glam::DVec3::new(1.0, 100.0, 1.0),
        height: 120.0,
        time: 0,
        partial_tick: 0.0,
        range: 2,
        fast: false,
        color: [1.0; 4],
    };
    let mut mesh = Mesh::default();
    let (rebuilt, uniform) = mesh.prepare(&input);
    assert!(rebuilt);
    assert_eq!(uniform.offset[1], 20.0);
    // A pack can move the layer through a stationary camera. Rebuild only as the
    // visible faces change, but update the draw offset even on a cache hit.
    for (height, offset, rebuild) in [
        (100.0, 0.0, true),
        (96.0, -4.0, false),
        (95.5, -4.5, true),
        (80.0, -20.0, false),
    ] {
        input.height = height;
        let (rebuilt, uniform) = mesh.prepare(&input);
        assert_eq!(rebuilt, rebuild);
        assert_eq!(uniform.offset[1], offset);
    }
}

#[test]
fn a_mod_cloud_colour_is_accepted_only_when_finite_and_in_range() {
    let original = [0.4, 0.5, 0.6, 0.7];
    assert_eq!(
        accepted_color(original, [0.0, 1.0, 0.25, 0.0]),
        [0.0, 1.0, 0.25, 0.0]
    );
    for edited in [
        [f32::NAN, 0.5, 0.5, 1.0],
        [0.5, f32::INFINITY, 0.5, 1.0],
        [0.5, 0.5, -0.1, 1.0],
        [0.5, 0.5, 0.5, 1.1],
    ] {
        assert_eq!(accepted_color(original, edited), original, "{edited:?}");
    }
}
