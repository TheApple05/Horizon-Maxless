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
