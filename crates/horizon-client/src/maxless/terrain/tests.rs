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
            for section in 8..24 {
                assert!(
                    a.sections[section].same_as(&b.sections[section - 8]),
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
            for y in [-64, -2, 68, 191, 319] {
                assert_eq!(chunk.block(x, y, z).0, 0);
            }
            for y in [-1, 67] {
                assert_eq!(chunk.block(x, y, z).0, terrain.mat.id(Block::Bedrock));
            }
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
    let mut buf = Buffer::new(0, 0, 0);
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
