use super::*;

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
            for section in SLAB_SECTIONS..HEIGHT / 16 {
                assert!(
                    a.sections[section].same_as(&b.sections[section - SLAB_SECTIONS]),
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
    assert!(entering.sections[SLAB_SECTIONS - 1].same_as(&a.sections[31]));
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
                for bits in 0..1 << SLABS {
                    let missing = std::array::from_fn(|i| bits & (1 << i) != 0);
                    let mut stitched = Chunk::with_layout(cx, cz, SHAPE.column());
                    // Distinct Arc with an edited block in every saved slice.
                    for s in &mut stitched.sections {
                        Arc::make_mut(s).set(14, t.mat.id(Block::Bricks));
                    }
                    let edits = stitched.sections.clone();
                    t.fill_missing_slabs(&mut stitched, missing);
                    for (i, section) in stitched.sections.iter().enumerate() {
                        if missing[i / SLAB_SECTIONS] {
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
fn adjacent_handoff_discards_old_light_and_keeps_authoritative_slabs() {
    let huge = BigInt::from(1) << 207usize;
    let window = |origin| crate::maxless::Window {
        world_id: [27; 16],
        origin,
        spawn_origin: 0.into(),
        settings: settings(),
    };
    let old = window(-huge);
    for dy in [-128, 128] {
        let new = window(&old.origin + dy);
        let prev = terrain(17, &old.origin, &old.settings);
        let mut next = terrain(17, &new.origin, &new.settings);
        let mut resident = prev.column(-2, 3);
        for section in &mut resident.sections {
            Arc::make_mut(section).light = crate::chunk::Light::Uniform(0x55);
        }
        let resident = Arc::new(resident);
        let snapshot = Handoff::capture(&old, &new, [&resident]);
        next.install_handoff(&new, snapshot);
        let reference = next.base_column(-2, 3);
        let mut restored = Chunk::with_layout(-2, 3, SHAPE.column());
        for section in &mut restored.sections[8..16] {
            Arc::make_mut(section).set(1, next.mat.id(Block::Bricks));
        }
        let saved = restored.sections.clone();
        next.fill_missing_slabs(&mut restored, std::array::from_fn(|i| i != 1));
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
    for (dy, id) in [(0, 27), (256, 27), (-128, 42)] {
        let mut new = window(&old.origin + dy);
        new.world_id = [id; 16];
        assert!(Handoff::capture(&old, &new, [&resident]).is_none());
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
    assert!(h.columns() <= Handoff::MAX_COLUMNS);
    assert!(h.columns() * (HEIGHT / 16 - SLAB_SECTIONS) * rock.heap_bytes() <= 16 * 1024 * 1024);
    assert_eq!(
        Arc::strong_count(&rock) - original,
        h.columns() * (HEIGHT / 16 - SLAB_SECTIONS)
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
