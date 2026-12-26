use super::*;
use crate::maxless::STRIDE;
const STEP_SECTIONS: usize = (STRIDE / SLAB_HEIGHT) as usize;

fn settings() -> crate::maxless::Settings {
    crate::maxless::Settings {
        floor: None,
        ceiling: None,
        spacing: 256,
        structures: true,
    }
}

fn terrain(seed: i64, origin: &BigInt, settings: &crate::maxless::Settings) -> Terrain {
    Terrain::with_materials(
        seed,
        origin,
        settings,
        Materials::for_test(),
        BiomeIds::for_test(),
    )
}

#[test]
fn stronghold_locator_and_twelve_inward_frames_agree() {
    let seed = 671233;
    let t = terrain(seed, &0.into(), &settings());
    let without = terrain(
        seed,
        &0.into(),
        &crate::maxless::Settings {
            structures: false,
            ..settings()
        },
    );
    assert_eq!(nearest_stronghold(seed, 0, 0), [440, 12, -424]);
    for (x, z) in [
        (i32::MIN, i32::MIN),
        (i32::MAX, i32::MIN),
        (i32::MIN, i32::MAX),
        (i32::MAX, i32::MAX),
    ] {
        let [cx, y, cz] = nearest_stronghold(seed, x, z);
        assert_eq!(nearest_stronghold(seed, cx, cz), [cx, y, cz]);
        let chunk = t.base_column(cx >> 4, cz >> 4);
        let plain = without.base_column(cx >> 4, cz >> 4);
        for i in -1..=1 {
            for (dx, dz, b) in [
                (-2, i, Block::FrameEast),
                (2, i, Block::FrameWest),
                (i, -2, Block::FrameSouth),
                (i, 2, Block::FrameNorth),
            ] {
                assert_eq!(chunk.get(cx + dx, y, cz + dz), t.mat.id(b));
                assert_ne!(plain.get(cx + dx, y, cz + dz), t.mat.id(b));
            }
        }
        assert_eq!(chunk.get(cx, y, cz), 0);
        assert_eq!(chunk.get(cx, y - 2, cz), t.mat.id(Block::Lava));
        assert_ne!(chunk.get(cx, y - 3, cz), 0);
        assert_eq!(chunk.get(cx, y, cz + 6), 0);
        // Outside the vaulted shell the existing strata remain untouched.
        for at in y - 4..=y + 5 {
            for dz in -8_i32..8 {
                for dx in -8_i32..8 {
                    if dx.abs() > 5 || dz.abs() > 6 || !(y - 3..=y + 4).contains(&at) {
                        assert_eq!(
                            chunk.get(cx + dx, at, cz + dz),
                            plain.get(cx + dx, at, cz + dz)
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn surface_lava_is_accessible_and_contained_with_tight_caps_and_no_structures() {
    for seed in [0, 671233, i64::MIN, i64::MAX] {
        let [x, y, z] = lava_spring(seed);
        assert!(x.abs().max(z.abs()) >= 19);
        assert!((SEA + 1..=105).contains(&y));
        let config = crate::maxless::Settings {
            floor: Some(0.into()),
            ceiling: Some(128.into()),
            structures: false,
            ..settings()
        };
        let t = terrain(seed, &0.into(), &config);
        let chunk = t.base_column(x >> 4, z >> 4);
        let lava = t.mat.id(Block::Lava);
        assert_eq!(chunk.get(x, y, z), lava);
        let mut sources = 0;
        for dz in -3..=3 {
            for dx in -4..=4 {
                let (wx, wz) = (x + dx, z + dz);
                if chunk.get(wx, y, wz) != lava {
                    continue;
                }
                sources += 1;
                assert_eq!(chunk.get(wx, y + 1, wz), 0);
                let stone = |id| {
                    [Block::Basalt, Block::Andesite, Block::Tuff]
                        .into_iter()
                        .any(|b| id == t.mat.id(b))
                };
                assert!(stone(chunk.get(wx, y - 1, wz)));
                for (sx, sz) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                    let side = chunk.get(wx + sx, y, wz + sz);
                    assert!(side == lava || stone(side));
                }
            }
        }
        assert_eq!(sources, 14);
    }
}

#[test]
fn spring_has_a_walkable_bank_a_backed_floor_and_clear_tree_crowns() {
    for seed in [671233, 0, 24, 243] {
        let [x, y, z] = lava_spring(seed);
        let protected = x.abs().max(z.abs()) <= 24;
        let radius = if protected { 5 } else { 8 };
        let t = terrain(seed, &0.into(), &settings());
        let mut tree_states = Vec::new();
        for tree in [
            materials::Tree::Oak,
            materials::Tree::Birch,
            materials::Tree::Spruce,
        ] {
            tree_states.push(t.mat.id(tree.trunk()));
            tree_states.extend((1..=6).map(|d| t.mat.state(tree.leaf_token(d))));
        }
        let mut bank = Vec::new();
        for cz in (z - radius) >> 4..=(z + radius) >> 4 {
            for cx in (x - radius) >> 4..=(x + radius) >> 4 {
                let chunk = t.base_column(cx, cz);
                for wz in (cz * 16).max(z - radius)..=(cz * 16 + 15).min(z + radius) {
                    for wx in (cx * 16).max(x - radius)..=(cx * 16 + 15).min(x + radius) {
                        let (dx, dz) = (wx - x, wz - z);
                        let top = t.surface(wx, wz);
                        if dx.abs() <= 5 && dz.abs() <= 5 {
                            let far = t.far_column(wx, wz);
                            for at in y..=top + 12 {
                                assert!(!tree_states.contains(&chunk.get(wx, at, wz)));
                                assert!(!tree_states.contains(&far_state(&far, at)));
                            }
                        }
                        if dx * dx + 2 * dz * dz < 16 {
                            for at in y - 5..y {
                                assert_ne!(chunk.get(wx, at, wz), 0, "{seed} below {wx} {at} {wz}");
                            }
                        } else {
                            assert!(top > SEA);
                            for at in top - 2..=top {
                                let state = chunk.get(wx, at, wz);
                                assert_ne!(state, 0, "{seed} bank {wx} {at} {wz}");
                                assert_ne!(state, t.mat.id(Block::Water));
                            }
                            bank.push(top);
                        }
                    }
                }
            }
        }
        let relief = bank.iter().max().unwrap() - bank.iter().min().unwrap();
        assert!(relief <= if protected { 6 } else { 4 });
    }
}

#[test]
fn ocean_start_has_a_dry_path_from_spawn_to_the_spring() {
    let seed = 24;
    let t = terrain(seed, &0.into(), &settings());
    for (x, z) in [(0, 96), (96, 0), (0, -96), (-96, 0)] {
        assert!(t.surface(x, z) <= SEA);
    }
    let [x, y, z] = lava_spring(seed);
    let steps = x.abs().max(z.abs());
    assert!((19..=24).contains(&steps));
    let mut previous = t.surface(0, 0);
    for step in 1..=steps - 4 {
        let (wx, wz) = (x * step / steps, z * step / steps);
        let top = t.surface(wx, wz);
        assert!(top > SEA && top.abs_diff(previous) <= 1);
        previous = top;
    }
    assert!(previous.abs_diff(y + 1) <= 2);
}

#[test]
fn progression_landmarks_match_cold_windows_and_individual_sections() {
    let seed = 671233;
    let config = crate::maxless::Settings {
        floor: Some(0.into()),
        ceiling: Some(128.into()),
        spacing: 435,
        ..settings()
    };
    let lower = terrain(seed, &0.into(), &config);
    let shifted = terrain(seed, &STRIDE.into(), &config);
    for [x, y, z] in [nearest_stronghold(seed, 0, 0), lava_spring(seed)] {
        let (cx, cz) = (x >> 4, z >> 4);
        let chunk = lower.base_column(cx, cz);
        let upper = shifted.base_column(cx, cz);
        for sy in (y - 5).div_euclid(16)..=(y + 9).div_euclid(16) {
            let bottom = sy * 16;
            let single =
                lower.generate_band::<true>(cx, cz, ColumnLayout::new(bottom, 16).unwrap());
            let expected = &chunk.sections[chunk.section_index(bottom).unwrap()];
            assert!(expected.same_as(&single.sections[0]));
            assert!(
                expected.same_as(&upper.sections[upper.section_index(bottom - STRIDE).unwrap()])
            );
        }
    }
}

#[test]
fn a_bedrock_roof_shades_distant_land_water_and_crowns_until_the_next_sky_opens() {
    let seed = 671233;
    // At spacing 4095, the mainland's source is Y = 230 + 2047.
    // A cap at that inclusive height blocks the source everywhere.
    let sample = |ceiling| {
        let t = Terrain::test_lod(
            seed,
            &0.into(),
            &crate::maxless::Settings {
                spacing: 4095,
                ceiling: Some(BigInt::from(ceiling)),
                ..settings()
            },
        );
        let mut columns = t.canopy_grid(-128, -128, 16, 16);
        columns.push(t.far_column(0, 0));
        columns
    };
    let low = sample(128);
    let sealed = sample(2277);
    let day = sample(2278);
    for view in [&low, &sealed] {
        assert!(
            view.iter()
                .all(|c| c.spans.iter().all(|s| s.light & 0xff == 0))
        );
    }
    assert!(day.last().unwrap().spans.iter().any(|s| s.light == 0xf0));
    for (sealed, day) in sealed.iter().zip(&day) {
        assert_eq!(sealed.surface, day.surface);
        // Spans with the same state may coalesce after darkening.
        let material = |column: &Column, y: i16| {
            column
                .spans
                .iter()
                .rev()
                .find_map(|s| (s.min <= y && y < s.max).then_some((s.state, s.biome)))
        };
        for y in MIN as i16..=MAX as i16 {
            assert_eq!(material(sealed, y), material(day, y));
        }
    }
}

#[test]
fn maxless_mainland_shade_survives_a_cut_below_the_island_and_leaves_its_top_lit() {
    let seed = 671233;
    let settings = crate::maxless::Settings {
        spacing: 512,
        ..settings()
    };
    let t = Terrain::test_lod(seed, &BigInt::ZERO, &settings);
    let layer = t.layers[0];
    assert!(layer.first);
    // Find real water under an unbroken island, independently of the
    // estimator. No direct ray can reach it within fourteen lateral steps.
    let (x, z) = (-640_i64..640)
        .step_by(8)
        .flat_map(|x| (-640_i64..640).step_by(8).map(move |z| (x, z)))
        .find(|&(x, z)| {
            layer.land(x, z).is_some()
                && mainland(t.seed, 0, x, z).top < SEA
                && (-14_i64..=14).all(|dx| {
                    let n = 14 - dx.abs();
                    (-n..=n).all(|dz| layer.land(x + dx, z + dz).is_some())
                })
        })
        .expect("island above mainland water");
    let land = layer.land(x, z).unwrap();
    let mut shade = daylight::MainlandShade::default();
    assert_eq!(shade.limit(&t, x, z, SEA, 0xc0f0), 0xc000);
    assert_eq!(shade.limit(&t, x, z, land.top, 0xd0), 0xd0);
    assert_eq!(
        daylight::MainlandShade::default().limit(&t, 0, 0, SEA, 0xf0),
        0xf0
    );
    for origin in [-384, -128, 0, 16, 128] {
        let terrain = Terrain::test_lod(seed, &BigInt::from(origin), &settings);
        let water = BlockStateId(terrain.mat.id(Block::Water));
        let column = terrain.far_column(x as i32, z as i32);
        let sea = column
            .spans
            .iter()
            .find(|s| s.state == water && i32::from(s.max) + origin == SEA + 1)
            .expect("same water surface on each projection");
        assert_eq!(sea.light & 0xff, 0, "origin {origin}");
        let cell = (z.rem_euclid(16) * 16 + x.rem_euclid(16)) as usize;
        let chunk = ((x >> 4) as i32, (z >> 4) as i32);
        let mut page: Box<[Column; 256]> = Box::new(std::array::from_fn(|_| Column::default()));
        page[cell] = column.clone();
        let paint = |col: &mut Column| {
            for s in &mut col.spans {
                if s.state == water {
                    s.light = 0xb0f0;
                }
            }
        };
        let water_light = |col: &Column| {
            col.spans
                .iter()
                .find(|s| s.state == water && i32::from(s.max) + origin == SEA + 1)
                .unwrap()
                .light
        };
        paint(&mut page[cell]);
        terrain.shade_saved(chunk, &mut page, None);
        assert_eq!(water_light(&page[cell]), 0xb000, "page at {origin}");
        if origin == 0 {
            page[cell].spans = page[cell]
                .spans
                .iter()
                .copied()
                .filter(|s| i32::from(s.max) <= land.bottom)
                .collect();
            paint(&mut page[cell]);
            terrain.shade_saved(chunk, &mut page, None);
            assert_eq!(water_light(&page[cell]), 0xb0f0, "excavated roof");
            terrain.shade_saved(chunk, &mut page, Some(&[false; SLABS]));
            assert_eq!(
                water_light(&page[cell]),
                0xb000,
                "unsaved roof remains in place"
            );
        }
        if origin == -384 {
            assert!(terrain.layers.is_empty(), "roof outside this whole frame");
        }
    }
}

#[test]
fn an_odd_spaced_ceiling_only_blocks_the_last_sky_even_after_wide_rebases() {
    // The lower sky is 2277 above this anchor, independent of the
    // window. Its stone roof is one whole spacing farther up.
    let anchor: BigInt = (BigInt::from(4095) << 207usize) + 2277;
    let settings = crate::maxless::Settings {
        spacing: 4095,
        ceiling: Some(&anchor + 4095),
        ..settings()
    };
    for shift in [-192_i32, -64, 64] {
        let origin = &anchor - 5 + shift;
        let far = Terrain::test_lod(671233, &origin, &settings);
        let at = |offset| far.far_sky.light(5 - shift + offset) >> 4;
        // A face can use light in the air just below it. Upward
        // propagation through air loses a level on each further step.
        assert_eq!(
            [at(-64), at(0), at(1), at(2), at(15), at(16), at(80)],
            [15, 15, 15, 14, 1, 0, 0]
        );
    }
}

#[test]
fn maxless_camera_sky_fades_above_the_last_source_across_shifts_and_jumps() {
    let anchor: BigInt = (BigInt::from(4095) << 207usize) + 2277;
    let cap: BigInt = &anchor + 4095;
    let mut hint = CeilingSky::from_hint(&cap.to_bytes_be().1, &BigInt::ZERO, 4095).unwrap();
    assert_eq!(hint.visibility(110.0), 1.0);
    for shift in [-128_i32, 0, 128] {
        hint.project(&(&anchor - 5 + shift));
        let y = f64::from(5 - shift);
        assert_eq!(hint.visibility(y), 1.0);
        assert_eq!(hint.visibility(y + 8.0), 0.5);
        assert_eq!(hint.visibility(y + 16.0), 0.0);
    }
    hint.project(&(&anchor + 3979));
    assert_eq!(hint.visibility(90.0), 0.0);
    hint.project(&BigInt::ZERO);
    assert_eq!(hint.visibility(110.0), 1.0);
    assert_eq!(hint.visibility(448.625), 1.0);
    hint.project(&128.into());
    assert_eq!(hint.visibility(320.625), 1.0);
    let shut = CeilingSky::from_hint(&[128], &BigInt::ZERO, 4095).unwrap();
    assert_eq!(shut.visibility(110.0), 0.0);
    assert_eq!(shut.visibility(-193.5), 0.0);
}

#[test]
fn distant_mesh_shows_the_exposed_surface_spring() {
    let seed = 671233;
    let [x, y, z] = lava_spring(seed);
    // Inspect the mainland horizon in a window ending below the sky islands.
    let origin = (y.div_euclid(16) + 1) * 16 - (MAX + 1);
    let y = y - origin;
    let t = terrain(
        seed,
        &origin.into(),
        &crate::maxless::Settings {
            spacing: 4096,
            ..settings()
        },
    );
    let near = t.base_column(x >> 4, z >> 4);
    let column = t.far_column(x, z);
    let top = column.surface.unwrap();
    assert_eq!(top.height, y + 1);
    assert_eq!(top.state.0, near.get(x, y, z));
    assert_eq!(top.state.0, t.mat.id(Block::Lava));
    assert!(
        column
            .spans
            .iter()
            .any(|s| i32::from(s.min) == y && s.state == top.state && s.light >> 12 == 15)
    );
}

#[test]
fn distant_spring_keeps_the_same_light_when_the_top_is_clipped() {
    let config = crate::maxless::Settings {
        spacing: 4096,
        ..settings()
    };
    let seed = 671233;
    let [x, y, z] = lava_spring(seed);
    assert_eq!((x, y, z), (88, 68, 184));
    let sample = |origin: i32| {
        let t = terrain(seed, &origin.into(), &config);
        let column = t.far_column(x, z + 2);
        let at = y - 5 - origin;
        let span = column
            .spans
            .iter()
            .find(|s| i32::from(s.min) <= at && at < i32::from(s.max))
            .expect("rim substrate");
        (span.state, span.biome, span.light)
    };
    let clipped = y - 5 - MAX;
    let low = sample(clipped);
    assert_eq!(low.2, 0, "the base is below the surface");
    assert_eq!(low, sample(clipped + 16));
    assert_eq!(low, sample(0));
}

#[test]
fn generated_sections_match_native_palette_order_width_and_words() {
    let mat = Materials::for_test();
    for colors in [1, 2, 15, 16, 17, 31] {
        let tokens: [u8; 4096] = std::array::from_fn(|i| {
            let (x, y, z) = (i % 16, i / 256, i / 16 % 16);
            ((x + 16 * (z / 3) + 17 * (y / 2)) % colors + 2) as u8
        });
        let native = Section::from_blocks(&tokens.map(|token| mat.state(token)));
        assert_eq!(native.palette_len(), colors);
        assert_eq!(mat.pack_blocks(&tokens).to_wire(), native.to_wire());
    }
    // A specified air block and untouched space can share the same registry state.
    let air = std::array::from_fn(|i| if i % 2 == 0 { 0 } else { Block::Air.token() });
    assert_eq!(
        mat.pack_blocks(&air).to_wire(),
        Section::default().blocks.to_wire()
    );
}

#[test]
fn overlapping_windows_agree_on_every_block_and_biome() {
    let huge: BigInt = (BigInt::from(1) << 207_usize) + 128;
    for origin in [BigInt::from(0), BigInt::from(-128), huge.clone(), -huge] {
        let settings = settings();
        let lower = terrain(15, &origin, &settings);
        let upper = terrain(15, &(&origin + 128), &settings);
        let coords = [(-2, 1), (4, -3), (5, -3)];
        let direct: Vec<_> = coords.iter().map(|&(x, z)| lower.column(x, z)).collect();
        for ((x, z), a) in coords.into_iter().zip(direct).rev() {
            let b = upper.column(x, z);
            for section in STEP_SECTIONS..HEIGHT / 16 {
                assert!(
                    a.sections[section].same_as(&b.sections[section - STEP_SECTIONS]),
                    "column {x} {z}, local section {section}, origin {origin}"
                );
            }
        }
    }
}

#[test]
fn bounds_clip_terrain_and_features_at_exact_global_altitudes() {
    let config = crate::maxless::Settings {
        floor: Some((-1).into()),
        ceiling: Some(67.into()),
        spacing: 128,
        structures: true,
    };
    let terrain = terrain(19, &BigInt::from(0), &config);
    let chunk = terrain.column(0, 0);
    for z in 0..16 {
        for x in 0..16 {
            for y in [MIN, -64, -2, 68, 191, 319, MAX] {
                assert_eq!(chunk.block(x, y, z).0, 0);
            }
            for y in [-1, 67] {
                assert_eq!(chunk.block(x, y, z).0, terrain.mat.id(Block::Bedrock));
            }
        }
    }
}

#[test]
fn bound_cutting_a_quart_keeps_its_biome_and_canonicalizes_the_void() {
    let origin = 0.into();
    let natural = terrain(671233, &origin, &settings()).base_column(-5, 1);
    for (floor, ceiling) in [(MIN + 2, MIN + 11), (49, 49), (MAX - 11, MAX - 2)] {
        let config = crate::maxless::Settings {
            floor: Some(floor.into()),
            ceiling: Some(ceiling.into()),
            ..settings()
        };
        let t = terrain(671233, &origin, &config);
        let c = t.base_column(-5, 1);
        for y in (MIN..=MAX).step_by(4) {
            for z in (0..16).step_by(4) {
                for x in (0..16).step_by(4) {
                    let expected = if y + 3 < floor || y > ceiling {
                        t.biomes.id(Biome::Plains)
                    } else {
                        natural.biome(x, y, z)
                    };
                    assert_eq!(
                        c.biome(x, y, z),
                        expected,
                        "quart {x},{y},{z}, bounds {floor}..={ceiling}"
                    );
                }
            }
        }
    }
}

#[test]
fn adjacent_handoff_matches_cold_geometry_when_entering_and_leaving_void() {
    for (cap, shift) in [(MAX + 5, STRIDE), (MIN - 5, -STRIDE)] {
        let config = crate::maxless::Settings {
            floor: (shift > 0).then(|| cap.into()),
            ceiling: (shift < 0).then(|| cap.into()),
            ..settings()
        };
        let window = |origin: i32| crate::maxless::Window {
            origin: origin.into(),
            spawn_origin: 0.into(),
            world_id: [17; 16],
            settings: config.clone(),
        };
        for (from, to) in [(0, shift), (shift, 0)] {
            let (old, new) = (window(from), window(to));
            let source = terrain(671233, &old.origin, &config);
            let mut dest = terrain(671233, &new.origin, &config);
            let resident = Arc::new(source.column(-5, 1));
            let expected = dest.column(-5, 1);
            let snapshot = Handoff::capture(&old, &new, [&resident]).expect("adjacent transfer");
            dest.install_handoff(&new, Some(snapshot));
            let got = dest.finish(dest.proto(&mut (), -5, 1));
            for (a, b) in got.sections.iter().zip(&expected.sections) {
                assert!(a.same_as(b));
            }
        }
    }
}

#[test]
fn ruin_supports_survive_a_cut_through_the_foundation() {
    // The stone gate is rooted at Y65, with one of its supporting corners
    // on Y66. The lower window ends at Y63, exactly on its bottom course.
    let config = crate::maxless::Settings {
        spacing: 512,
        ..settings()
    };
    let upper = terrain(671233, &(-256).into(), &config);
    let lower = terrain(671233, &(-384).into(), &config);
    let bricks = upper.mat.id(Block::Bricks);
    let a = upper.column(272, -254);
    let b = lower.column(272, -254);
    assert_eq!(a.block(4364, 319, -4063).0, bricks);
    assert_eq!(b.block(4364, MAX, -4063).0, bricks);
    assert!(a.sections[31].same_as(&b.sections[39]));
    let slab = ColumnLayout::new(MAX + 1 - STRIDE, STRIDE).unwrap();
    let entering = lower.generate_band::<true>(272, -254, slab);
    assert!(entering.sections[STEP_SECTIONS - 1].same_as(&a.sections[31]));
}

#[test]
fn sky_layer_filter_keeps_every_reachable_displaced_belt() {
    let remote = BigInt::from(1) << 207_usize;
    for spacing in [128, 379, 4096] {
        let drift = (spacing / 16_i32).min(24);
        for base in [BigInt::from(0), remote.clone(), -remote.clone()] {
            // Sweep both window edges across the first belt, a far belt
            // and the end of the continental sky, including off-stride frames.
            for step in -40..=40 {
                let origin = &base + step * 16;
                let seed = terrain_seed(671233);
                let actual = sky_layers(seed, &origin, local(&BigInt::ZERO, &origin), spacing);
                let bottom = &origin + MIN;
                let top = &origin + MAX;
                let (first, _) = split(&(&bottom - FIRST_ISLAND), spacing);
                let (last, _) = split(&(&top - FIRST_ISLAND), spacing);
                let mut i = first - 2_i32;
                let last = last + 2_i32;
                let mut expected = Vec::new();
                while i <= last {
                    if i.sign() != Sign::Minus {
                        let hash = noise::altitude_seed(seed ^ 857, &i);
                        let offset = ((hash >> 17) % (2 * drift + 1) as u64) as i32 - drift;
                        let datum = &i * spacing + FIRST_ISLAND + offset;
                        if &datum + ISLAND_REACH >= bottom && &datum - ISLAND_REACH <= top {
                            expected.push((hash, local(&datum, &origin), i == BigInt::ZERO));
                        }
                    }
                    i += 1;
                }
                let actual = actual
                    .iter()
                    .map(|l| (l.seed, l.datum, l.first))
                    .collect::<Vec<_>>();
                assert_eq!(actual, expected, "spacing {spacing}, origin {origin}");
            }
        }
    }
}

#[test]
fn far_slices_build_only_the_fields_their_visible_spans_use() {
    let far = BigInt::from(1) << 32768_usize;
    let config = crate::maxless::Settings {
        spacing: 4096,
        ..settings()
    };
    // The middle of a wide sky gap can still be any distance from zero.
    let gap = Terrain::test_lod(671233, &(&far + 2064), &config);
    assert!(gap.layers.is_empty());
    assert_eq!(gap.far_column(12, -51), Column::default());
    assert!(gap.caves.get().is_none() && gap.deposits.get().is_none());

    let y = -far + 16;
    let capped = crate::maxless::Settings {
        floor: Some(&y + MAX),
        ..config.clone()
    };
    let cap = Terrain::test_lod(671233, &y, &capped);
    let column = cap.far_column(-37, 111);
    let [span] = column.spans.as_slice() else {
        panic!("bedrock cap only")
    };
    assert_eq!(
        (span.min, span.max, span.state.0, span.light),
        (MAX as i16, (MAX + 1) as i16, cap.mat.id(Block::Bedrock), 0)
    );
    assert!(cap.caves.get().is_none() && cap.deposits.get().is_none());

    let sky = -&y;
    let clipped = crate::maxless::Settings {
        ceiling: Some(&sky + MIN - 1),
        spacing: 128,
        ..config.clone()
    };
    let outside = Terrain::test_lod(671233, &sky, &clipped);
    assert!(outside.layers.is_empty());
    assert_eq!(outside.far_column(12, -51), Column::default());

    let deep = Terrain::test_lod(671233, &y, &config);
    let column = deep.far_column(-37, 111);
    assert!(!column.spans.is_empty());
    assert!(deep.caves.get().is_some() && deep.deposits.get().is_none());
    // A detailed generation request may follow a coarse one on the same
    // Terrain. Filling veins and geodes cannot mutate previously sampled rock.
    let _ = deep.base_column(-3, 6);
    assert!(deep.deposits.get().is_some());
    assert_eq!(deep.far_column(-37, 111), column);
}

#[test]
fn far_mainland_subsoil_matches_native_across_a_section_cut() {
    let cfg = crate::maxless::Settings {
        structures: false,
        ..settings()
    };
    let t = terrain(671233, &BigInt::ZERO, &cfg);
    for skin in [Block::Grass, Block::Sand] {
        let (x, z, top) = (-512..=512)
            .step_by(8)
            .flat_map(|x| (-512..=512).step_by(8).map(move |z| (x, z)))
            .find_map(|(x, z)| {
                let land = mainland(t.seed, t.zero, x, z);
                (land.skin == skin && land.top.rem_euclid(16) < 3 && !t.entrances(land, x, z))
                    .then_some((x as i32, z as i32, land.top))
            })
            .expect("soil crossing a section boundary");
        let native = t.base_column(x >> 4, z >> 4);
        let entire = t.far_column(x, z);
        let cut = top.div_euclid(16) * 16;
        for start in [cut - 16, cut] {
            let rows = Rows {
                start,
                end: start + 16,
            };
            let section = t.geology::<true>(x, z, rows);
            for y in (top - 3).max(start)..=top.min(rows.end - 1) {
                let expected = native.get(x, y, z);
                assert_eq!(far_state(&entire, y), expected, "whole {x} {y} {z}");
                assert_eq!(far_state(&section, y), expected, "cut {x} {y} {z}");
            }
        }
    }
}

#[test]
fn maxless_cave_mouth_matches_the_surface_and_the_same_cut_through_a_new_frame() {
    let seed = 671233;
    let cfg = crate::maxless::Settings {
        spacing: 512,
        structures: false,
        ..settings()
    };
    let a = terrain(seed, &BigInt::ZERO, &cfg);
    let (x, z, top) = (-256..256)
        .flat_map(|x| (-256..256).map(move |z| (x, z)))
        .find_map(|(x, z)| {
            let g = mainland(a.seed, 0, x, z);
            (a.entrances(g, x, z)
                && a.caves().open_at_surface(x, z, g.top)
                && a.layers.iter().all(|l| l.land(x, z).is_none()))
            .then_some((x as i32, z as i32, g.top))
        })
        .expect("open entrance outside spawn");
    let native = a.base_column(x >> 4, z >> 4);
    let far = a.far_column(x, z);
    assert_eq!(far.surface, a.lod_surface(&mut (), x, z));
    assert_eq!(native.get(x, top, z), 0);
    assert_eq!(far_state(&far, top), 0);
    let moved = Terrain::test_lod(seed, &BigInt::from(128), &cfg);
    let offset = moved.far_column(x, z);
    for y in top - 12..=top {
        let block = far_state(&far, y);
        assert_eq!(block, far_state(&offset, y - 128), "changed at {y}");
        assert_eq!(
            block == 0,
            native.get(x, y, z) == 0,
            "wrong cave occupancy at {y}"
        );
    }
}

#[test]
fn maxless_cave_open_floor_stays_sunlit_across_a_cut_above_it() {
    let seed = 671233;
    let cfg = crate::maxless::Settings {
        spacing: 512,
        structures: false,
        ..settings()
    };
    let a = terrain(seed, &BigInt::ZERO, &cfg);
    // Choose an actual open shaft without an island above it. Find the
    // exposed rock in the full generator independently of the LOD path.
    let (x, z, top, y) = (-256..256)
        .flat_map(|x| (-256..256).map(move |z| (x, z)))
        .find_map(|(x, z)| {
            let g = mainland(a.seed, 0, x, z);
            if !a.entrances(g, x, z)
                || !a.caves().open_at_surface(x, z, g.top)
                || a.layers.iter().any(|l| l.land(x, z).is_some())
            {
                return None;
            }
            let line = a.caves().line(x, z);
            let depth = (1..=63).find(|&d| !a.caves().sample(&line, g.top - d, d, true).open())?;
            if depth < 36 {
                return None;
            }
            let (x, z) = (x as i32, z as i32);
            let native = a.base_column(x >> 4, z >> 4);
            let top = (g.top - depth..=g.top)
                .rev()
                .find(|&y| native.get(x, y, z) != 0)?;
            (top == g.top - depth).then_some((x, z, g.top, top))
        })
        .expect("deep open shaft");
    let shifted = (y - MAX + 15).div_euclid(16) * 16;
    assert!(top - shifted > caves::LAST && y - shifted <= MAX);
    let mut expected = None;
    for origin in [0, 128, shifted, -128] {
        let b = Terrain::test_lod(seed, &BigInt::from(origin), &cfg);
        let floor = y - origin;
        let all = b.geology::<true>(x, z, Rows::ALL);
        assert_eq!(
            all.surface.unwrap().height,
            floor + 1,
            "{x} {z} floor {y}, origin {origin}"
        );
        assert_eq!(b.geology::<false>(x, z, Rows::ALL).surface, all.surface);
        let part = Rows {
            start: floor.div_euclid(16) * 16,
            end: floor.div_euclid(16) * 16 + 16,
        };
        let section = b.geology::<true>(x, z, part);
        for c in [&all, &section] {
            let exposed = c.spans.last().unwrap();
            assert_eq!(i32::from(exposed.max), floor + 1);
            assert_eq!(exposed.light & 255, 0xf0, "open rock with direct sunlight");
            let material = (exposed.state, exposed.biome);
            assert_eq!(*expected.get_or_insert(material), material);
        }
    }
}

#[test]
fn distant_caves_do_not_fill_with_stone_when_the_surface_enters_view() {
    let lower = terrain(671233, &(-384).into(), &settings());
    let upper = terrain(671233, &(-256).into(), &settings());
    let at = |column: &Column, y: i32| {
        column.spans.iter().find_map(|s| {
            (i32::from(s.min)..i32::from(s.max))
                .contains(&y)
                .then_some((s.state, s.biome, s.light))
        })
    };
    for (x, z) in [(0, 0), (-32, 127), (142, -53), (4364, -4063)] {
        let a = lower.far_column(x, z);
        let b = upper.far_column(x, z);
        assert_eq!(a.surface, lower.lod_surface(&mut (), x, z));
        assert_eq!(b.surface, upper.lod_surface(&mut (), x, z));
        if (x, z) == (0, 0) {
            assert_eq!(at(&a, -200 + 384), None);
            assert_eq!(at(&b, -200 + 256), None);
        }
        for y in MIN..=MAX - STRIDE {
            assert_eq!(at(&a, y + STRIDE), at(&b, y), "at {x} {} {z}", y - 256);
        }
    }
}

#[test]
fn disabling_structures_removes_masonry_but_keeps_the_hillside() {
    let enabled = settings();
    let disabled = crate::maxless::Settings {
        structures: false,
        ..settings()
    };
    let gate = terrain(1337, &0.into(), &enabled).column(-10, -3);
    let natural = terrain(1337, &0.into(), &disabled);
    let hillside = natural.column(-10, -3);
    let masonry = natural.mat.id(Block::MossyBricks);
    assert_eq!(gate.block(-156, 85, -46).0, masonry);
    // The lintel replaces a real branch. The unvisited far tile must not
    // put the missing leaf back in the gap used for unvisited structures.
    let enabled = Terrain::test_lod(1337, &0.into(), &enabled);
    let raw = natural.far_column(-156, -46);
    let wooded = tree_kinds(&natural);
    assert_eq!(wooded[far_state(&raw, 91) as usize], 2);
    assert_eq!(wooded[gate.get(-156, 91, -46) as usize], 0);
    assert_eq!(
        wooded[far_state(&enabled.far_column(-156, -46), 91) as usize],
        0
    );
    assert_ne!(hillside.block(-156, 85, -46).0, masonry);
    for y in MIN..70 {
        assert_eq!(gate.block(-156, y, -46).0, hillside.block(-156, y, -46).0);
    }
}

#[test]
fn deep_caverns_do_not_repeat_after_a_64_bit_period() {
    let config = settings();
    let origin = -(BigInt::from(1) << 181_usize);
    let delta = BigInt::from(1) << 64_usize;
    let a = terrain(31, &origin, &config).column(2, -5);
    let b = terrain(31, &(&origin - delta), &config).column(2, -5);
    let mut solid = 0;
    let mut air = 0;
    let mut different = 0;
    for y in MIN..=MAX {
        for z in (0..16).step_by(2) {
            for x in (0..16).step_by(2) {
                let one = a.block(x, y, z).0;
                let two = b.block(x, y, z).0;
                if one == 0 {
                    air += 1;
                } else {
                    solid += 1;
                }
                different += usize::from(one != two);
            }
        }
    }
    assert!(air > 100 && solid > 100 && different > 100);
}

#[test]
fn spawn_is_dry_open_and_supported_across_seeds() {
    for seed in [-1, 0, 1, 8371] {
        let terrain = terrain(seed, &0.into(), &settings());
        let chunk = terrain.column(0, 0);
        let top = terrain.surface(0, 0);
        assert!(top > SEA);
        assert!(
            matches!(chunk.block(0, top, 0).0, id if id == terrain.mat.id(Block::Grass) || id == terrain.mat.id(Block::Podzol))
        );
        assert_eq!(chunk.block(0, top + 2, 0).0, 0);
        for y in top + 2..=MAX {
            assert_eq!(chunk.block(0, y, 0).0, 0);
        }
    }
}

#[test]
fn maxless_estuary_riverbed_matches_water_depth_across_cuts_and_saved_edits() {
    let cfg = crate::maxless::Settings {
        spacing: 512,
        ..settings()
    };
    for origin in [0, 128] {
        let t = Terrain::test_lod(671233, &BigInt::from(origin), &cfg);
        for (x, z, y, light) in [(22, 151, 52, 0x50), (-13, 165, 53, 0x60)] {
            let y = y - origin;
            let fresh = t.far_column(x, z);
            let bed = |c: &Column| {
                c.spans
                    .iter()
                    .find(|s| i32::from(s.max) == y + 1)
                    .unwrap()
                    .light
            };
            assert_eq!(bed(&fresh), light);
            let cut = t.geology::<true>(
                x,
                z,
                Rows {
                    start: y - 1,
                    end: y + 1,
                },
            );
            assert_eq!(bed(&cut), light);
            let mut page = Box::new(std::array::from_fn(|_| Column::default()));
            let i = ((z & 15) * 16 + (x & 15)) as usize;
            page[i] = fresh.clone();
            for s in &mut page[i].spans {
                s.light = 0xb0f0;
            }
            t.shade_saved((x >> 4, z >> 4), &mut page, None);
            assert_eq!(bed(&page[i]), 0xb000 | light);
            let water = page[i]
                .spans
                .iter_mut()
                .find(|s| i32::from(s.min) == y + 1)
                .unwrap();
            assert_eq!(water.light, 0xb0f0);
            water.max = water.min + 1;
            for s in &mut page[i].spans {
                s.light = 0xb0f0;
            }
            t.shade_saved((x >> 4, z >> 4), &mut page, None);
            assert_eq!(bed(&page[i]), 0xb0e0);
        }
    }
}

#[test]
fn maxless_saved_estuary_keel_restores_the_natural_shadow_and_preserves_emission() {
    let cfg = crate::maxless::Settings {
        spacing: 512,
        ..settings()
    };
    // The bright rectangle at the left of the estuary is page (9, 2).
    for origin in [0, 128] {
        let t = Terrain::test_lod(671233, &BigInt::from(origin), &cfg);
        let fresh = t.far_column(150, 40);
        let land = t.first_sky.unwrap().land(150, 40).unwrap();
        let mut page = Box::new(std::array::from_fn(|_| Column::default()));
        let i = 8 * 16 + 6;
        page[i] = fresh.clone();
        for s in &mut page[i].spans {
            s.light = 0xb0f0;
        }
        t.shade_saved((9, 2), &mut page, None);
        let light = |col: &Column, y: i32| {
            col.spans
                .iter()
                .find(|s| i32::from(s.min) <= y && y < i32::from(s.max))
                .map(|s| s.light)
        };
        assert_eq!(light(&fresh, land.bottom), Some(0));
        for y in land.bottom..=land.top {
            assert_eq!(
                light(&page[i], y),
                light(&fresh, y).map(|v| v | 0xb000),
                "row {y} at {origin}"
            );
        }
    }
}

#[test]
fn maxless_far_keel_keeps_native_stone_bands_and_takes_the_shadow_below_it() {
    let seed = 671233;
    let cfg = crate::maxless::Settings {
        spacing: 512,
        ..settings()
    };
    let a = terrain(seed, &BigInt::ZERO, &cfg);
    let b = Terrain::test_lod(seed, &BigInt::from(128), &cfg);
    let layer = a.layers[0];
    let (x, z, land) = (-256..=256)
        .step_by(4)
        .flat_map(|x| (-256..=256).step_by(4).map(move |z| (x, z)))
        .find_map(|(x, z)| {
            let island = layer.land(x, z)?;
            (island.bottom > MAINLAND_REACH
                && island.top - island.bottom > 28
                && (-14..=14_i64).all(|dx| {
                    let d = 14 - dx.abs();
                    (-d..=d).all(|dz| layer.land(x + dx, z + dz).is_some())
                }))
            .then_some((x as i32, z as i32, island))
        })
        .expect("wide island");
    let native = a.base_column(x >> 4, z >> 4);
    let column = a.far_column(x, z);
    let moved = b.far_column(x, z);
    let sky = |c: &Column, y: i32| {
        c.spans
            .iter()
            .find(|s| i32::from(s.min) <= y && y < i32::from(s.max))
            .map(|s| s.light & 0xff)
    };
    assert_eq!(sky(&column, land.bottom), Some(0));
    assert_eq!(sky(&column, land.top), Some(0xf0));
    for y in land.bottom..=land.top {
        let state = far_state(&column, y);
        assert_eq!(state, native.get(x, y, z), "mismatched layer at {y}");
        assert_eq!(state, far_state(&moved, y - 128));
        assert_eq!(sky(&column, y), sky(&moved, y - 128));
    }
}

#[test]
fn distant_sky_islands_have_open_air_above_and_below() {
    let origin = BigInt::from(1) << 200_usize;
    let terrain = terrain(9, &origin, &settings());
    // Look for an island thick enough for mining directly by its envelope.
    // Checking the emitted column then catches a filled-in underside or an
    // island represented only in the distant mesh.
    let (x, z, land) = terrain
        .layers
        .iter()
        .find_map(|layer| {
            (0..160).step_by(8).find_map(|x| {
                (0..160).step_by(8).find_map(|z| {
                    let land = layer.land(x, z)?;
                    (land.bottom > MIN + 2 && land.top < MAX - 15 && land.top - land.bottom > 20)
                        .then_some((x, z, land))
                })
            })
        })
        .unwrap();
    let c = terrain.column((x / 16) as i32, (z / 16) as i32);
    let (x, z) = (x as i32, z as i32);
    assert_eq!(c.block(x, land.bottom - 1, z).0, 0);
    assert_ne!(c.block(x, land.bottom, z).0, 0);
    assert_ne!(c.block(x, land.top, z).0, 0);
    assert_eq!(c.block(x, land.top + 14, z).0, 0);
    let far = terrain.far_column(x, z);
    assert!(
        far.spans
            .as_slice()
            .iter()
            .any(|s| i32::from(s.min) == land.bottom)
    );
}
#[test]
fn island_arch_is_open_in_the_native_column_and_distant_mesh() {
    let config = crate::maxless::Settings {
        spacing: 512,
        ..settings()
    };
    let t = terrain(671233, &512.into(), &config);
    let (x, z, low, high) = t
        .layers
        .iter()
        .find_map(|layer| {
            (-256..=256).step_by(4).find_map(|x| {
                (-192..=192).step_by(4).find_map(|z| {
                    let (lo, hi) = layer.land(x, z)?.arch?;
                    (lo > MIN && hi < MAX && hi - lo >= 5).then_some((x as i32, z as i32, lo, hi))
                })
            })
        })
        .expect("rock bridge in the reference archipelago");
    let c = t.column(x >> 4, z >> 4);
    assert_ne!(c.block(x, low - 1, z).0, 0);
    assert_ne!(c.block(x, high + 1, z).0, 0);
    let far = t.far_column(x, z);
    for y in low..=high {
        assert_eq!(c.block(x, y, z).0, 0);
        assert!(
            far.spans
                .as_slice()
                .iter()
                .all(|s| y < i32::from(s.min) || y >= i32::from(s.max))
        );
    }
}

#[test]
fn cave_growth_keeps_its_support_and_matches_shifted_windows() {
    let config = settings();
    let lower = terrain(671233, &(-1024).into(), &config);
    let upper = terrain(671233, &(-896).into(), &config);
    let mut found = [false; 4];
    for (cx, cz) in [(-4, -3), (-2, 2), (0, 0), (4, 1), (3, -3), (-3, 3), (0, 4)] {
        let lo = lower.column(cx, cz);
        let hi = upper.column(cx, cz);
        for y in 64..=MAX {
            for z in 0..16 {
                for x in 0..16 {
                    let id = lo.block(x, y, z).0;
                    assert_eq!(id, hi.block(x, y - 128, z).0);
                    let attachment = if id == lower.mat.id(Block::BerryVine)
                        || id == lower.mat.id(Block::Root)
                        || id == lower.mat.id(Block::Vine)
                        || id == lower.mat.id(Block::VineBody)
                    {
                        Some((0, 1))
                    } else if id == lower.mat.id(Block::SpikeDown) {
                        Some((1, 1))
                    } else if id == lower.mat.id(Block::Lichen)
                        || id == lower.mat.id(Block::Azalea)
                        || id == lower.mat.id(Block::Bloom)
                        || id == lower.mat.id(Block::Cluster)
                    {
                        Some((2, -1))
                    } else if id == lower.mat.id(Block::SpikeUp) {
                        Some((3, -1))
                    } else {
                        None
                    };
                    if let Some((feature, dy)) = attachment {
                        let support = if y + dy > MAX {
                            hi.block(x, y + dy - 128, z).0
                        } else {
                            lo.block(x, y + dy, z).0
                        };
                        assert_ne!(support, 0, "unsupported growth at {cx},{cz} {x},{y},{z}");
                        found[feature] = true;
                    }
                }
            }
        }
    }
    assert_eq!(found, [true; 4]);
}

#[test]
fn geode_cutting_an_offscreen_anchor_removes_only_the_severed_growth() {
    let t = terrain(103, &0.into(), &settings());
    let mut buf = Buffer::new(0, 0, 0, SHAPE.column());
    for lane in [0, 15] {
        t.grow(
            &mut buf,
            lane,
            MAX + 2,
            -5,
            Block::VineBody,
            Block::BerryVine,
        );
    }
    buf.clear_growth_for_geode(0, MAX + 3, 0, 1);
    for y in MAX - 3..=MAX {
        assert_eq!(buf.blocks[(y - MIN) as usize * 256], 0);
        assert_ne!(buf.blocks[(y - MIN) as usize * 256 + 15], 0);
    }
}

#[test]
fn missing_slabs_match_full_generation_and_leave_authoritative_sections_alone() {
    let huge = BigInt::from(1) << 207usize;
    for origin in [0.into(), 128.into(), (-256).into(), huge.clone(), -huge] {
        for (floor, ceiling, spacing) in [
            (None, None, 128),
            (Some(&origin + 68), Some(&origin + 198), 4096),
        ] {
            let config = crate::maxless::Settings {
                floor,
                ceiling,
                spacing,
                structures: true,
            };
            let t = terrain(671233, &origin, &config);
            for (cx, cz) in [(0, 0), (-6, 4), (-17, -10)] {
                let full = t.base_column(cx, cz);
                // Retain all 32 coarse patterns and exercise every
                // native section as a lone hole and a lone saved edit.
                let coarse = (0u64..32).map(|bits| {
                    (0..5)
                        .map(|i| (((bits >> i) & 1) * 255) << (i * 8))
                        .sum::<u64>()
                });
                let fine = (0..SLABS).flat_map(|i| [1u64 << i, !(1u64 << i)]);
                for bits in coarse.chain(fine).chain([0x5555555555, 0xaaaaaaaaaa]) {
                    let missing = std::array::from_fn(|i| bits & (1u64 << i) != 0);
                    let mut stitched = Chunk::with_layout(cx, cz, SHAPE.column());
                    // Distinct Arc with an edited block in every saved slice.
                    for s in &mut stitched.sections {
                        Arc::make_mut(s).set(14, t.mat.id(Block::Bricks));
                    }
                    let edits = stitched.sections.clone();
                    t.fill_missing_slabs(&mut stitched, missing);
                    for (i, section) in stitched.sections.iter().enumerate() {
                        if missing[i] {
                            assert!(
                                section.same_as(&full.sections[i]),
                                "origin {origin}, {cx},{cz}, mask {bits}, section {i}"
                            );
                        } else {
                            assert!(Arc::ptr_eq(section, &edits[i]));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn section_aligned_shifts_preserve_geodes_and_cave_growth_at_every_phase() {
    let deep = -(BigInt::from(1u8) << 207usize);
    let recipe = settings();
    for seed in [17, 671233] {
        let direct = terrain(seed, &deep, &recipe);
        for shift in (-112..=112).step_by(16).filter(|&d| d != 0) {
            let moved = terrain(seed, &(&deep + shift), &recipe);
            for (cx, cz) in [(-2, 3), (-4, -1), (0, 0), (9, -31)] {
                let a = direct.base_column(cx, cz);
                let b = moved.base_column(cx, cz);
                for (i, section) in a.sections.iter().enumerate() {
                    let j = i as i32 - shift / 16;
                    if let Some(other) = b.sections.get(j as usize) {
                        assert!(
                            section.same_as(other),
                            "seed {seed}, shift {shift}, {cx} {i} {cz}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn adjacent_handoff_discards_old_light_and_keeps_authoritative_slabs() {
    let huge = BigInt::from(1) << 207usize;
    let window = |origin| crate::maxless::Window {
        world_id: [27; 16],
        origin,
        spawn_origin: 0.into(),
        settings: settings(),
    };
    let old = window(-huge);
    for dy in [-624, -256, -128, -16, 16, 128, 256, 624] {
        let new = window(&old.origin + dy);
        let prev = terrain(17, &old.origin, &old.settings);
        let mut next = terrain(17, &new.origin, &new.settings);
        let mut resident = prev.column(-2, 3);
        for section in &mut resident.sections {
            Arc::make_mut(section).light = crate::chunk::Light::Uniform(0x55);
        }
        let resident = Arc::new(resident);
        let snapshot = Handoff::capture(&old, &new, [&resident]);
        assert!(snapshot.is_some());
        next.install_handoff(&new, snapshot);
        let reference = next.base_column(-2, 3);
        let mut restored = Chunk::with_layout(-2, 3, SHAPE.column());
        for section in &mut restored.sections[8..16] {
            Arc::make_mut(section).set(1, next.mat.id(Block::Bricks));
        }
        let saved = restored.sections.clone();
        next.fill_missing_slabs(
            &mut restored,
            std::array::from_fn(|i| !(8..16).contains(&i)),
        );
        for (i, (a, b)) in restored
            .sections
            .iter()
            .zip(&reference.sections)
            .enumerate()
        {
            if (8..16).contains(&i) {
                assert!(Arc::ptr_eq(a, &saved[i]));
            } else {
                assert!(a.same_as(b));
            }
        }
        assert_eq!(resident.sections[8].light.get(1), 0x55);
        let got = next.proto(&mut (), -2, 3).downcast::<Chunk>().unwrap();
        for (a, b) in got.sections.iter().zip(&reference.sections) {
            assert!(a.same_as(b));
        }
    }
    let resident = Arc::new(Chunk::with_layout(0, 0, SHAPE.column()));
    for (dy, id) in [(0, 27), (17, 27), (640, 27), (-640, 27), (-128, 42)] {
        let mut new = window(&old.origin + dy);
        new.world_id = [id; 16];
        assert!(Handoff::capture(&old, &new, [&resident]).is_none());
    }
}

#[test]
fn maxless_handoff_skips_only_empty_sky_before_enumerating_columns() {
    let first = BigInt::from(1) << 65_536usize;
    let column = Arc::new(Chunk::with_layout(0, 0, SHAPE.column()));
    for spacing in [128, 513, 1024, 3079, 4096] {
        for offset in (0..4096).step_by(16) {
            let origin = &first + offset;
            let mut recipe = settings();
            recipe.spacing = spacing as u32;
            let mut next = crate::maxless::Window {
                world_id: [8; 16],
                origin,
                spawn_origin: BigInt::ZERO,
                settings: recipe,
            };
            let mut old = next.clone();
            old.origin -= 128;
            let reach = ISLAND_REACH + (spacing / 16).min(24);
            let bottom = &next.origin + MIN - reach;
            let top = &next.origin + MAX + reach;
            let last = (&top - FIRST_ISLAND) / spacing;
            let expected = last * spacing + FIRST_ISLAND >= bottom;
            let capture = |old: &crate::maxless::Window, next: &crate::maxless::Window| {
                let source = std::iter::once_with(|| {
                    assert!(expected || next.settings.ceiling.is_some());
                    &column
                });
                Handoff::capture(old, next, source).is_some()
            };
            assert_eq!(capture(&old, &next), expected);
            next.settings.ceiling = Some(top - reach);
            old.settings.clone_from(&next.settings);
            assert!(capture(&old, &next));
            old.origin += 65_536;
            assert!(!capture(&old, &next));
        }
    }
}

#[test]
fn handoff_retention_is_bounded_and_releases_old_sections() {
    let w = |origin: i32| crate::maxless::Window {
        world_id: [6; 16],
        origin: origin.into(),
        spawn_origin: 0.into(),
        settings: settings(),
    };
    let rock = Arc::new(Section {
        blocks: Section::from_blocks(&std::array::from_fn(|i| i as u32)),
        ..Default::default()
    });
    let mut columns: Vec<_> = (0..Handoff::MAX_COLUMNS + 40)
        .map(|x| {
            let mut chunk = Chunk::with_layout(x as i32, 0, SHAPE.column());
            chunk.sections.fill(rock.clone());
            Arc::new(chunk)
        })
        .collect();
    let original = Arc::strong_count(&rock);
    let h = Handoff::capture(&w(-1024), &w(-896), &columns).unwrap();
    assert!(h.columns() < Handoff::MAX_COLUMNS);
    assert!(h.columns() * (HEIGHT / 16 - STEP_SECTIONS) * rock.heap_bytes() <= 64 * 1024 * 1024);
    assert_eq!(
        Arc::strong_count(&rock) - original,
        h.columns() * (HEIGHT / 16 - STEP_SECTIONS)
    );
    drop(h);
    assert_eq!(Arc::strong_count(&rock), original);
    assert!(Handoff::capture(&w(1), &w(129), &columns).is_none());

    // Air and single-material columns can span the whole streaming square.
    // Extra columns are excluded even when their geometry is shared.
    let uniform = Arc::new(Section::default());
    for c in &mut columns {
        Arc::make_mut(c).sections.fill(uniform.clone());
    }
    let h = Handoff::capture(&w(-1024), &w(-1152), &columns).unwrap();
    assert_eq!(h.columns(), Handoff::MAX_COLUMNS);
    assert_eq!(h.columns(), 29 * 29);
}

fn tree_kinds(t: &Terrain) -> [u8; 256] {
    let mut kinds = [0; 256];
    for tree in [
        materials::Tree::Oak,
        materials::Tree::Birch,
        materials::Tree::Spruce,
    ] {
        kinds[t.mat.id(tree.trunk()) as usize] = 1;
        for distance in 1..=6 {
            kinds[t.mat.state(tree.leaf_token(distance)) as usize] = 2;
        }
    }
    kinds
}

fn far_state(c: &Column, y: i32) -> u32 {
    c.spans
        .iter()
        .rev()
        .find(|s| i32::from(s.min) <= y && y < i32::from(s.max))
        .map_or(0, |s| s.state.0)
}

#[test]
fn far_trees_match_native_blocks_and_leaf_distances_in_stacked_forests() {
    for (seed, origin, spacing, cx, cz) in [
        (671233, 0, 256, 11, -6),
        (671233, 0, 256, -19, -12),
        (24, 912, 256, -41, 32),
        (-477, 65552, 128, 127, -91),
    ] {
        let t = Arc::new(Terrain::test_lod(
            seed,
            &origin.into(),
            &crate::maxless::Settings {
                spacing,
                ..settings()
            },
        ));
        let kinds = tree_kinds(&t);
        let native = t.base_column(cx, cz);
        let mut sampler = t.clone().lod_sampler();
        let tile = sampler.grid(cx * 16, cz * 16, 1, 16);
        let mut wood = 0;
        for (i, c) in tile.iter().enumerate() {
            let x = cx * 16 + (i % 16) as i32;
            let z = cz * 16 + (i / 16) as i32;
            assert_eq!(c.surface, sampler.sample(x, z));
            let mut got = [0; HEIGHT];
            for span in c.spans.iter().filter(|s| kinds[s.state.0 as usize] != 0) {
                got[(i32::from(span.min) - MIN) as usize..(i32::from(span.max) - MIN) as usize]
                    .fill(span.state.0);
            }
            for (off, &id) in got.iter().enumerate() {
                let y = MIN + off as i32;
                let expected = native.get(x, y, z);
                if kinds[expected as usize] != 0 {
                    wood += 1;
                    assert_eq!(id, expected, "tree at {x} {} {z}", origin + y);
                } else {
                    assert_eq!(id, 0, "extra tree at {x} {} {z}", origin + y);
                }
            }
        }
        assert!(wood > 0);
    }
}

#[test]
fn far_crown_and_trunk_survive_a_big_address_cut_and_a_bedrock_ceiling() {
    let origin = BigInt::from(1) << 207_usize;
    let cfg = crate::maxless::Settings {
        spacing: 379,
        ..settings()
    };
    let t = Terrain::test_lod(24, &origin, &cfg);
    // Select a real tree whose trunk crosses a section face, near a chunk edge.
    let crown = t
        .layers
        .iter()
        .find_map(|&layer| {
            (-48..=48).find_map(|gz| {
                (-48..=48).find_map(|gx| {
                    let anchor = canopy::Anchor::at(layer.seed, gx, gz);
                    if !(anchor.x.rem_euclid(16) <= 2 || anchor.z.rem_euclid(16) >= 13) {
                        return None;
                    }
                    let c = t.crown(anchor, Some(layer), None, MIN, MAX + 1)?;
                    let seam = (c.base.div_euclid(16) + 1) * 16;
                    (c.base < seam
                        && seam < c.base + c.height
                        && (MIN + 2..=MAX - 2).contains(&seam))
                    .then_some(c)
                })
            })
        })
        .expect("clipped island tree");
    let seam = (crown.base.div_euclid(16) + 1) * 16;
    let abs = &origin + seam;
    let lower = Terrain::test_lod(24, &(&abs - (MAX + 1)), &cfg);
    let upper = Terrain::test_lod(24, &(&abs - MIN), &cfg);
    let cap = Terrain::test_lod(
        24,
        &origin,
        &crate::maxless::Settings {
            ceiling: Some(abs),
            ..cfg
        },
    );
    let kinds = tree_kinds(&t);
    let mut native = std::collections::HashMap::new();
    let mut trunk = [false; 2];
    for x in crown.anchor.x as i32 - 3..=crown.anchor.x as i32 + 3 {
        for z in crown.anchor.z as i32 - 3..=crown.anchor.z as i32 + 3 {
            let chunk = native
                .entry((x >> 4, z >> 4))
                .or_insert_with(|| t.base_column(x >> 4, z >> 4));
            let below = lower.far_column(x, z);
            let above = upper.far_column(x, z);
            let capped = cap.far_column(x, z);
            for y in seam - 2..=seam + 2 {
                let want = chunk.get(x, y, z);
                let got = if y < seam {
                    far_state(&below, MAX + 1 + y - seam)
                } else {
                    far_state(&above, MIN + y - seam)
                };
                assert_eq!(kinds[got as usize], kinds[want as usize]);
                if kinds[want as usize] != 0 {
                    assert_eq!(want, got);
                }
                if kinds[want as usize] == 1 {
                    trunk[usize::from(y >= seam)] = true;
                }
                let capped = far_state(&capped, y);
                if y == seam {
                    assert_eq!(capped, t.mat.id(Block::Bedrock));
                } else if y > seam {
                    assert_eq!(capped, 0);
                } else if kinds[want as usize] != 0 {
                    assert_eq!(capped, want);
                }
            }
        }
    }
    assert_eq!(trunk, [true, true]);
}

#[test]
fn far_tree_tiles_use_the_same_footprints_as_individual_samples() {
    let t = Arc::new(Terrain::test_lod(671233, &0.into(), &settings()));
    let mut sampler = t.clone().lod_sampler();
    let kinds = tree_kinds(&t);
    for width in [1, 2, 4, 8, 16] {
        let tile = sampler.grid(144, -128, width, 16);
        let mut wooded = 0;
        for (i, c) in tile.iter().enumerate() {
            let x = 144 + (i % 16) as i32 * width;
            let z = -128 + (i / 16) as i32 * width;
            assert_eq!(*c, sampler.reduced_column(x, z, width));
            if c.spans.iter().any(|s| kinds[s.state.0 as usize] != 0) {
                wooded += 1;
                assert!(c.spans.windows(2).all(|r| r[0].max <= r[1].min));
            }
        }
        if width <= 4 {
            assert!(wooded > 0);
        } else {
            assert_eq!(wooded, 0);
        }
    }
}

#[test]
fn far_mips_keep_native_trunks_and_discard_sparse_floating_leaves() {
    let t = Terrain::test_lod(671233, &0.into(), &settings());
    let kinds = tree_kinds(&t);
    for width in [2, 4] {
        let mut sparse = 0;
        let mut supported = 0;
        let mut dense = 0;
        for (cx, cz) in [(11, -6), (-19, -12), (0, 0)] {
            let native = t.base_column(cx, cz);
            for dz in (0..16).step_by(width as usize) {
                for dx in (0..16).step_by(width as usize) {
                    let (x, z) = (cx * 16 + dx, cz * 16 + dz);
                    let far = t.preview::<true>(x, z, width);
                    for y in MIN..=MAX {
                        let mut air = 0;
                        let mut leaves = 0;
                        let mut trunks = 0;
                        for iz in 0..width {
                            for ix in 0..width {
                                let id = native.get(x + ix, y, z + iz);
                                if id == 0 {
                                    air += 1;
                                } else {
                                    match kinds[id as usize] {
                                        1 => trunks += 1,
                                        2 => leaves += 1,
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if leaves + trunks == 0 || air + leaves + trunks != width * width {
                            continue;
                        }
                        let expected = if leaves + trunks >= air {
                            dense += 1;
                            if leaves >= trunks { 2 } else { 1 }
                        } else if trunks > 0 {
                            supported += 1;
                            1
                        } else {
                            sparse += 1;
                            0
                        };
                        assert_eq!(
                            kinds[far_state(&far, y) as usize],
                            expected,
                            "width {width} at {x}/{y}/{z}"
                        );
                    }
                }
            }
        }
        assert!(sparse > 0 && supported > 0 && dense > 0, "width {width}");
    }
}
