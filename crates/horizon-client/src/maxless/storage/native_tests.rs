use super::*;
use crate::biome::Biomes;
use horizon_assets::resource_source::ResourceRoot;
use horizon_core::nbt::Tag;
use horizon_world::{DATA_VERSION, registry::BlockRegistry};

pub(super) fn resources() -> (&'static BlockRegistry, Arc<Biomes>) {
    static REGISTRY: OnceLock<BlockRegistry> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| {
        BlockRegistry::from_nbt(&Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            (
                "states",
                Tag::List(vec![
                    Tag::String("minecraft:air".into()),
                    Tag::String("minecraft:stone".into()),
                ]),
            ),
            (
                "defaults",
                Tag::compound([
                    ("minecraft:air", Tag::Int(0)),
                    ("minecraft:stone", Tag::Int(1)),
                ]),
            ),
        ]))
        .unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data/minecraft/worldgen/biome");
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("plains.json"),
        br#"{"effects":{"water_color":0}}"#,
    )
    .unwrap();
    let resources = ResourceRoot::directory(dir.path().to_owned());
    let biomes = Biomes::load_for_server(&resources).unwrap();
    (registry, Arc::new(biomes))
}

pub(super) fn assets(registry: &'static BlockRegistry) -> crate::assets::Assets {
    crate::assets::Assets {
        registry,
        properties: crate::assets::Properties::for_tests(&[
            (true, false, false, false),
            (false, false, true, true),
        ]),
        material_states: [horizon_world::registry::BlockStateId(1); 6],
        blocks_fluid_flow: Default::default(),
    }
}

#[test]
fn native_slab_bytes_match_a_full_save_with_light_heights_and_scheduled_ticks() {
    use horizon_core::{
        position::BlockPos,
        ticks::{SavedTick, TickPriority, TickTypeId},
    };
    use horizon_world::fluid::FluidKind;

    let (registry, biomes) = resources();
    let tables = save::SaveTables::new(&assets(registry));
    let context = BackendContext {
        registry,
        biomes: &biomes,
        tables: Some(&tables),
        shape: SHAPE,
    };
    let mut chunk = empty_column(0, 0);
    chunk.lit = true;
    Arc::make_mut(&mut chunk.sections[10]).light = Light::Uniform(0x37);
    chunk.set(3, 60, 7, 1);
    chunk.set(3, 60, 7, 0);
    chunk.set(6, 77, 4, 1);
    let mut extras = save::ChunkExtras {
        last_update: 27,
        ..Default::default()
    };
    extras.root.insert("InhabitedTime".into(), Tag::Long(13));
    extras.root.insert("example:mod".into(), Tag::Int(41));
    extras.block_entities.push(Tag::compound([
        ("id", Tag::String("example:custom".into())),
        ("x", Tag::Int(6)),
        ("y", Tag::Int(77)),
        ("z", Tag::Int(4)),
        ("payload", Tag::IntArray(vec![1, 2, 3])),
    ]));
    for y in [447, -192, 320, 191, 63] {
        let tick = SavedTick {
            kind: TickTypeId(1),
            pos: BlockPos::new(2, y, 7),
            delay: 9,
            priority: TickPriority::High,
        };
        extras.fluid_ticks.push(SavedTick {
            kind: TickTypeId(FluidKind::Water.tick_id()),
            ..tick
        });
        extras.block_ticks.push(tick);
    }
    chunk.saved = Some(Arc::new(extras));
    let full = save::encode_with(&chunk, registry, &biomes, Some(&tables), SHAPE);
    let native = save::encode_maxless(&chunk, &context);
    assert!(full.tag.get("Heightmaps").is_some());
    assert!(native.tag.get("Heightmaps").is_none());
    let lit = |tag: &NamedTag| {
        matches!(tag.tag.get("sections"), Some(Tag::List(list))
            if list.iter().any(|s| s.get("SkyLight").is_some() && s.get("BlockLight").is_some()))
    };
    assert!(lit(&full));
    assert!(!lit(&native));
    for key in ["block_ticks", "fluid_ticks"] {
        assert!(matches!(native.tag.get(key), Some(Tag::List(list)) if list.len() == 5));
    }
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    let store = Store::with_generator(dir.path(), BigInt::ZERO, empty_column).unwrap();
    let baseline = store
        .encode("region", (0, 0), &BackendRecord::Tag(&full))
        .unwrap();
    let actual = store
        .encode(
            "region",
            (0, 0),
            &BackendRecord::Chunk(&chunk, context, None),
        )
        .unwrap();
    assert!(actual.iter().all(Option::is_some));
    assert!(actual == baseline, "the encoded v3 payloads changed");
}

#[test]
fn a_mined_out_section_stays_air_and_missing_sections_get_their_new_terrain() {
    let (registry, biomes) = resources();
    let dir = tempfile::tempdir().unwrap();
    let context = || BackendContext {
        registry,
        biomes: &biomes,
        tables: None,
        shape: SHAPE,
    };
    let generate = |x, z| {
        let mut chunk = empty_column(x, z);
        for y in [-192, -64, 64, 192, 320] {
            chunk.set(2, y, 3, 1);
        }
        chunk
    };
    create_test_store(dir.path()).unwrap();
    let write = Store::with_generator(dir.path(), BigInt::ZERO, generate).unwrap();
    assert!(write.load_chunk(0, 0, &context()).unwrap().is_none());
    let mut column = generate(0, 0);
    column.set(2, 64, 3, 0);
    column.set(4, 447, 5, 1);
    column.lit = true;
    write
        .write(
            "region",
            &[((0, 0), BackendRecord::Chunk(&column, context(), None))],
        )
        .unwrap();
    drop(write);

    let shifted = Store::with_generator(dir.path(), 128.into(), generate).unwrap();
    let BackendChunk::Chunk(mut restored) = shifted.load_chunk(0, 0, &context()).unwrap().unwrap()
    else {
        panic!("expected a native column")
    };
    assert!(!restored.light_loaded);
    assert_eq!(restored.sections.len(), 40);
    assert_eq!(restored.get(2, -192, 3), 1);
    assert_eq!(restored.get(2, -64, 3), 0);
    assert_eq!(restored.get(2, 64, 3), 1);
    assert_eq!(restored.get(2, 192, 3), 1);
    assert_eq!(restored.get(2, 320, 3), 1);
    assert_eq!(restored.world_surface(4, 5, |v| v == 0), 320);
    assert_eq!(restored.world_surface(2, 3, |v| v == 0), 321);
    restored.set(4, 319, 5, 0);
    shifted
        .write(
            "region",
            &[((0, 0), BackendRecord::Chunk(&restored, context(), None))],
        )
        .unwrap();
    drop(shifted);

    let original = Store::with_generator(dir.path(), BigInt::ZERO, |_, _| {
        panic!("all slabs were saved")
    })
    .unwrap();
    let BackendChunk::Chunk(back) = original.load_chunk(0, 0, &context()).unwrap().unwrap() else {
        panic!("expected a native column")
    };
    assert_eq!(back.get(2, -64, 3), 1);
    assert_eq!(back.get(2, 64, 3), 0);
    assert_eq!(back.get(2, -192, 3), 1);
    assert_eq!(back.get(4, 447, 5), 0);
    assert_eq!(back.world_surface(2, 3, |v| v == 0), 321);
}

#[test]
#[ignore = "daily"]
fn deep_saved_tiles_use_their_own_sky_and_keep_luminous_blocks() {
    use crate::streaming::ChunkGenerator;

    let path = std::path::PathBuf::from(std::env::var_os("HORIZON_TEST_RESOURCES").unwrap());
    let assets = Arc::new(crate::assets::Assets::load(&path).unwrap());
    let registry = assets.registry;
    let facts = crate::blocks::BlockFacts::load(&path, registry).unwrap();
    let tables = Arc::new(LightTables::load(&path, registry, &facts).unwrap());
    let (_, biomes) = resources();
    let root = tempfile::tempdir().unwrap();
    let low = test_window((-640).into());
    let high = Window {
        origin: 0.into(),
        ..low.clone()
    };
    Store::create(root.path(), 147, &low).unwrap();
    let open = |window: &Window| {
        let terrain = Terrain::new(
            147,
            window.origin.clone(),
            registry,
            &biomes,
            &window.settings,
        )
        .unwrap();
        let terrain = Arc::new(terrain);
        let store = Store::open(
            root.path(),
            147,
            window,
            terrain.clone(),
            tables.clone(),
            assets.properties.clone(),
        )
        .unwrap();
        let save = Arc::new(save::SaveDir::with_backend(
            window.auxiliary_dir(root.path()),
            SHAPE,
            Arc::new(store),
        ));
        Arc::new(save::Persistent {
            inner: terrain,
            save,
            registry: assets.clone(),
            biomes: biomes.clone(),
        })
    };
    let mut column = empty_column(0, 0);
    let stone = registry.default_state("minecraft:stone").unwrap().0;
    let glow = registry.default_state("minecraft:glowstone").unwrap().0;
    for x in 0..16 {
        for z in 0..16 {
            column.set(x, 16, z, if x < 8 { stone } else { glow });
        }
    }
    let context = BackendContext {
        registry,
        biomes: &biomes,
        tables: None,
        shape: SHAPE,
    };
    let below = open(&low);
    below
        .save
        .maxless_store()
        .unwrap()
        .write(
            "region",
            &[((0, 0), BackendRecord::Chunk(&column, context, None))],
        )
        .unwrap();
    // No saved transient light. The platform is at Y -624, well below
    // the lowest natural sky. The owner above has a sky at its local 16.
    let sample = |column: &crate::lod::Column| {
        let span = column
            .spans
            .iter()
            .find(|s| s.min <= 16 && 16 < s.max)
            .unwrap();
        (span.state.0, span.light)
    };
    let own = below.lod_sampler().grid(0, 0, 4, 16);
    assert_eq!(sample(&own[0]), (stone, 0));
    assert_eq!(sample(&own[2]), (glow, 0xf000));
    let above = open(&high);
    let source = above
        .save
        .adjacent_lod(&high, 147, -640, -192..448, assets.clone(), biomes.clone())
        .unwrap();
    let grid = source.sampler().grid(0, 0, 4, 16);
    assert_eq!(sample(&grid[0]), (stone, 0));
    assert_eq!(sample(&grid[2]), (glow, 0xf000));
}

#[test]
fn maxless_far_tiles_keep_pending_edits_and_mined_air_across_a_shift() {
    use crate::streaming::{ChunkGenerator, Proto};
    use horizon_world::registry::BlockStateId;

    // Opposite corners of a tile in the negative quadrant. Both saved
    // columns must override the procedural floor, including the empty one.
    const BUILT: Coord = (-1, -16);
    const MINED: Coord = (-16, -1);
    struct Floor(i32);
    impl Floor {
        fn column(&self, x: i32, z: i32) -> Chunk {
            let mut chunk = empty_column(x, z);
            for i in 0..256 {
                chunk.set(i & 15, self.0, i >> 4, 1);
            }
            chunk
        }
    }
    impl ChunkGenerator for Floor {
        type Worker = ();
        fn worker(&self) {}
        fn proto(&self, _: &mut (), x: i32, z: i32) -> Proto {
            Box::new(self.column(x, z))
        }
        fn finish(&self, proto: Proto) -> Chunk {
            *proto.downcast::<Chunk>().unwrap()
        }
        fn lod_surface(&self, _: &mut (), _: i32, _: i32) -> Option<crate::lod::Surface> {
            Some(crate::lod::Surface {
                height: self.0 + 1,
                state: BlockStateId(1),
                water: None,
                biome: 0,
            })
        }
    }

    let root = tempfile::tempdir().unwrap();
    create_test_store(root.path()).unwrap();
    let (registry, biomes) = resources();
    let open = |origin: i32| {
        let window = test_window(origin.into());
        let store = Store::with_generator(root.path(), origin.into(), move |x, z| {
            let mut chunk = Floor(112 - origin).column(x, z);
            // A natural block in the newly exposed band, outside the
            // first window and not part of either saved edit.
            if (x, z) == BUILT && chunk.section_index(500 - origin).is_some() {
                chunk.set(4, 500 - origin, 5, 1);
            }
            chunk
        })
        .unwrap();
        let save = Arc::new(save::SaveDir::with_backend(
            window.auxiliary_dir(root.path()),
            SHAPE,
            Arc::new(store),
        ));
        let sampler = Arc::new(save::Persistent {
            inner: Arc::new(Floor(112 - origin)),
            save: save.clone(),
            registry: Arc::new(assets(registry)),
            biomes: biomes.clone(),
        })
        .lod_sampler();
        (save, sampler)
    };

    let (save, mut sampler) = open(0);
    assert_eq!(
        sampler.grid(-256, -256, 16, 16)[15].surface.unwrap().height,
        113
    );
    // The writer cannot commit yet. A disk-only mask would still report
    // this tile empty, and an earlier per-column miss would hide the edit.
    assert_eq!(sampler.sample(-16, -256).unwrap().height, 113);
    let blocked = save.maxless_store().unwrap().writer.lock().unwrap();
    save.save_later(
        &[
            Arc::new(Floor(240).column(BUILT.0, BUILT.1)),
            Arc::new(empty_column(MINED.0, MINED.1)),
        ],
        registry,
        &biomes,
    )
    .unwrap();
    let pending = sampler.grid(-256, -256, 16, 16);
    assert_eq!(pending[15].spans.last().unwrap().max, 241);
    assert!(pending[240].spans.is_empty());
    drop(blocked);
    save.flush_durable().unwrap();
    drop((sampler, save));

    let (save, mut sampler) = open(128);
    let mask = save
        .maxless_store()
        .unwrap()
        .lod_coverage(-16, -16, 16)
        .unwrap();
    assert_eq!(mask[0], 1 << 15);
    assert_eq!(mask[15], 1);
    let shifted = sampler.grid(-256, -256, 16, 16);
    assert_eq!(shifted[0].surface.unwrap().height, -15);
    assert!(
        shifted[15]
            .spans
            .iter()
            .any(|span| (span.min, span.max) == (112, 113))
    );
    assert!(shifted[240].spans.is_empty());
    sampler.request_detail(&[BUILT, MINED], [0, 0]);
    let details = sampler.drain_details();
    assert_eq!(details.len(), 2);
    assert_eq!(details[0].1[0].surface.unwrap().height, 113);
    assert_eq!(details[0].1[5 * 16 + 4].surface.unwrap().height, 373);
    assert!(details[1].1.iter().all(|c| c.spans.is_empty()));

    // Edit the excavation in the higher window. Returning to the original
    // origin must see this new block at absolute 18, not its former air.
    let mut changed = empty_column(MINED.0, MINED.1);
    changed.set(5, -110, 6, 1);
    save.save_later(&[Arc::new(changed)], registry, &biomes)
        .unwrap();
    save.flush_durable().unwrap();
    drop((sampler, save));
    let (_save, mut back) = open(0);
    assert_eq!(back.sample(-251, -10).unwrap().height, 19);
    assert!(back.sample(-256, -16).is_none());
    assert!(!root.path().join("maxless/windows").exists());
}

#[test]
fn a_narrow_chunk_cannot_overwrite_a_wide_columns_outer_slabs() {
    let (registry, biomes) = resources();
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    let context = |shape| BackendContext {
        registry,
        biomes: &biomes,
        tables: None,
        shape,
    };
    let store = Store::with_generator(dir.path(), 0.into(), empty_column).unwrap();
    let mut wide = empty_column(1, 2);
    wide.set(4, -192, 5, 1);
    wide.set(4, 447, 5, 1);
    let write = |chunk, shape| {
        store.write(
            "region",
            &[((1, 2), BackendRecord::Chunk(chunk, context(shape), None))],
        )
    };
    write(&wide, SHAPE).unwrap();
    let narrow = Chunk::empty(1, 2);
    assert!(write(&narrow, SHAPE).is_err());
    assert!(write(&narrow, crate::chunk::LevelShape::OVERWORLD).is_err());
    let BackendChunk::Chunk(restored) = store.load_chunk(1, 2, &context(SHAPE)).unwrap().unwrap()
    else {
        panic!("expected a native column")
    };
    assert_eq!(restored.get(4, -192, 5), 1);
    assert_eq!(restored.get(4, 447, 5), 1);
}

#[test]
fn queued_edits_and_entity_movement_survive_retiring_the_originating_save() {
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    let (registry, biomes) = resources();
    let view = |origin: i32| {
        let store = Store::with_generator(dir.path(), origin.into(), empty_column).unwrap();
        save::SaveDir::with_backend(dir.path().to_owned(), SHAPE, Arc::new(store))
    };
    let entity = |n, y: f64| {
        Tag::compound([
            ("id", Tag::String("minecraft:pig".into())),
            ("UUID", Tag::IntArray(vec![0, 0, 0, n])),
            (
                "Pos",
                Tag::List(
                    [0.75, y, 0.75]
                        .into_iter()
                        .map(|p| Tag::Double(p.to_bits()))
                        .collect(),
                ),
            ),
        ])
    };
    let here = view(0);
    let mut blocks = empty_column(0, 0);
    blocks.set(2, -159, 3, 1);
    blocks.set(2, 112, 3, 1);
    here.save_later(&[Arc::new(blocks)], registry, &biomes)
        .unwrap();
    here.save_entities_later(vec![(
        (0, 0),
        vec![entity(1, -158.875), entity(2, 113.25), entity(3, 200.5)],
    )])
    .unwrap();
    assert_eq!(
        here.load(0, 0, registry, &biomes).unwrap().get(2, 112, 3),
        1
    );
    here.flush_durable().unwrap();
    drop(here);

    let higher = view(128);
    let mut blocks = higher.load(0, 0, registry, &biomes).unwrap();
    assert_eq!(blocks.get(2, -16, 3), 1);
    assert_eq!(
        higher.try_load_entities(0, 0).unwrap(),
        [entity(2, -14.75), entity(3, 72.5)]
    );
    blocks.set(2, -16, 3, 0);
    higher
        .save_later(&[Arc::new(blocks)], registry, &biomes)
        .unwrap();
    // Remove entity 2 and move entity 3 up into a previously absent slab.
    higher
        .save_entities_later(vec![((0, 0), vec![entity(3, 333.25)])])
        .unwrap();
    higher.flush_durable().unwrap();
    drop(higher);

    let back = view(0);
    let blocks = back.load(0, 0, registry, &biomes).unwrap();
    assert_eq!(blocks.get(2, -159, 3), 1);
    assert_eq!(blocks.get(2, 112, 3), 0);
    assert_eq!(back.try_load_entities(0, 0).unwrap(), [entity(1, -158.875)]);
    let above = view(256);
    assert_eq!(above.try_load_entities(0, 0).unwrap(), [entity(3, 205.25)]);
}

#[test]
fn native_fallback_after_a_bad_read_cannot_replace_the_corrupt_column() {
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    let (registry, biomes) = resources();
    let store = Arc::new(Store::with_generator(dir.path(), 0.into(), empty_column).unwrap());
    let save = save::SaveDir::with_backend(dir.path().to_owned(), SHAPE, store.clone());
    let mut original = empty_column(0, 0);
    original.set(3, 71, 4, 1);
    save.save(&[Arc::new(original)], registry, &biomes).unwrap();
    save.flush_durable().unwrap();
    store
        .writer
        .lock()
        .unwrap()
        .execute(
            "UPDATE slabs SET payload=x'01' WHERE bottom=?1",
            [store.keys[1].stored()],
        )
        .unwrap();
    assert!(save.load(0, 0, registry, &biomes).is_none());
    assert!(save.storage_failure().is_some());
    assert!(
        save.save_later(&[Arc::new(empty_column(0, 0))], registry, &biomes)
            .is_err()
    );
    assert!(save.flush_durable().is_err());
    let raw: Vec<u8> = store
        .reader
        .lock()
        .unwrap()
        .query_row(
            "SELECT payload FROM slabs WHERE bottom=?1",
            [store.keys[1].stored()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(raw, [1]);
}

#[test]
fn a_roof_alone_can_affect_an_unvisited_column_and_mined_air_replaces_it() {
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    let (registry, biomes) = resources();
    let context = || BackendContext {
        registry,
        biomes: &biomes,
        tables: None,
        shape: SHAPE,
    };
    let origin = -(BigInt::from(1u8) << 612usize);
    let above = Store::with_generator(dir.path(), &origin + 640, empty_column).unwrap();
    let boundary: Arc<Mutex<Overrides>> = Arc::default();
    let observed = boundary.clone();
    let below = Store::with_loader(
        dir.path(),
        0,
        &test_window(origin.clone()),
        576,
        move |chunk, missing, intervals| {
            fill_missing(chunk, missing, |x, z| {
                let mut c = empty_column(x, z);
                c.set(7, 95, 1, 1);
                c
            })?;
            *observed.lock().unwrap() = intervals;
            Ok(())
        },
    )
    .unwrap();
    assert!(below.load_chunk(0, 0, &context()).unwrap().is_none());
    let mut roof = empty_column(0, 0);
    for y in [-192, -65, -64, -48] {
        roof.set(3, y, 5, 1);
    }
    let save = |c: &Chunk| {
        above
            .write(
                "region",
                &[((0, 0), BackendRecord::Chunk(c, context(), None))],
            )
            .unwrap()
    };
    save(&roof);
    // The stored upper window begins exactly one block above our top.
    // Only the light boundary should see it, never raw terrain queries.
    assert!(below.read_tag("region", 0, 0).unwrap().is_none());
    assert!(below.saved_chunk_positions().unwrap().is_empty());
    assert_eq!(below.lod_coverage(0, 0, 4).unwrap()[0], 1);
    let BackendChunk::Chunk(here) = below.load_chunk(0, 0, &context()).unwrap().unwrap() else {
        panic!()
    };
    assert_eq!(here.get(7, 95, 1), 1);
    assert_eq!(here.get(3, -192, 5), 0);
    {
        let rows = boundary.lock().unwrap();
        assert_eq!(
            rows.iter().map(|(y, _)| *y).collect::<Vec<_>>(),
            (28..=36).collect::<Vec<_>>()
        );
        assert_eq!(rows[0].1.get(crate::chunk::index(3, 0, 5)), 1);
        assert_eq!(rows[7].1.get(crate::chunk::index(3, 15, 5)), 1);
        assert_eq!(rows[8].1.get(crate::chunk::index(3, 0, 5)), 1);
    }
    save(&empty_column(0, 0));
    assert!(below.load_chunk(0, 0, &context()).unwrap().is_some());
    let air = boundary.lock().unwrap();
    assert_eq!(air.len(), 9);
    assert!(air.iter().all(|(_, s)| s.is_uniform(0)));

    // No probe needed at this depth. The same upper window is invisible.
    let at_night = Store::with_generator(dir.path(), origin, empty_column).unwrap();
    assert!(at_night.load_chunk(0, 0, &context()).unwrap().is_none());
    assert_eq!(at_night.lod_coverage(0, 0, 4).unwrap(), [0; 16]);
}

#[test]
fn sparsely_edited_sky_uses_the_exact_upper_slab_and_rejects_corrupt_geometry() {
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    let (registry, biomes) = resources();
    let context = || BackendContext {
        registry,
        biomes: &biomes,
        tables: None,
        shape: SHAPE,
    };
    let origin = BigInt::from(1u8) << 512usize;
    let above = Store::with_generator(dir.path(), &origin + 4096, empty_column).unwrap();
    let mut roof = empty_column(-7, 23);
    roof.set(3, 447, 2, 1);
    above
        .write(
            "region",
            &[((-7, 23), BackendRecord::Chunk(&roof, context(), None))],
        )
        .unwrap();
    let below = Store::with_loader(
        dir.path(),
        0,
        &test_window(origin),
        4543,
        |chunk, missing, overrides| {
            assert_eq!(overrides.len(), 40);
            assert_eq!(overrides[0].0, 244);
            assert_eq!(overrides[39].0, 283);
            assert_eq!(overrides[39].1.get(crate::chunk::index(3, 15, 2)), 1);
            fill_missing(chunk, missing, empty_column)
        },
    )
    .unwrap();
    assert!(below.load_chunk(-7, 23, &context()).unwrap().is_some());
    assert!(below.load_chunk(-7, 24, &context()).unwrap().is_none());
    above
        .writer
        .lock()
        .unwrap()
        .execute(
            "UPDATE slabs SET payload=x'00' WHERE bottom=?1",
            [above.keys[4].stored()],
        )
        .unwrap();
    assert!(below.load_chunk(-7, 23, &context()).is_err());
    assert!(below.storage_failure().is_some());
}

#[test]
fn a_pending_snapshot_keeps_its_own_edits_but_loads_the_roof_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    create_test_store(dir.path()).unwrap();
    let (registry, biomes) = resources();
    let context = || BackendContext {
        registry,
        biomes: &biomes,
        tables: None,
        shape: SHAPE,
    };
    let above = Store::with_generator(dir.path(), 640.into(), empty_column).unwrap();
    let mut roof = empty_column(2, 3);
    roof.set(7, -192, 5, 1);
    above
        .write(
            "region",
            &[((2, 3), BackendRecord::Chunk(&roof, context(), None))],
        )
        .unwrap();
    let store = Store::with_loader(
        dir.path(),
        0,
        &test_window(0.into()),
        448,
        |chunk, missing, overrides| {
            fill_missing(chunk, missing, |_, _| {
                panic!("pending blocks supersede the database")
            })?;
            assert_eq!(overrides.len(), 1);
            assert_eq!(overrides[0].0, 28);
            assert_eq!(overrides[0].1.get(crate::chunk::index(7, 0, 5)), 1);
            Ok(())
        },
    )
    .unwrap();
    let mut earlier = empty_column(2, 3);
    earlier.set(1, 74, 2, 1);
    store
        .write(
            "region",
            &[((2, 3), BackendRecord::Chunk(&earlier, context(), None))],
        )
        .unwrap();
    let mut pending = empty_column(2, 3);
    pending.set(4, 74, 2, 1);
    pending.light_loaded = true;
    pending.lit = true;
    let layer = pending.section_index(74).unwrap();
    Arc::make_mut(&mut pending.sections[layer]).light = Light::Uniform(7);
    let raw = save::encode_with(&pending, registry, &biomes, None, SHAPE);
    let mut snapshot = save::decode_saved_full(&raw, &context()).unwrap();
    assert!(snapshot.light_loaded);
    store.attach_to_pending(&mut snapshot, &context()).unwrap();
    assert_eq!(snapshot.get(1, 74, 2), 0);
    assert_eq!(snapshot.get(4, 74, 2), 1);
    assert!(!snapshot.light_loaded);
    assert!(!snapshot.lit);
    assert_eq!(snapshot.sections[layer].light(0), 0xf0);
}

/// This exercises the same receiver twice: first while the upper owns newer
/// geometry than SQLite, then after a durable upper save, close and reopen.
#[test]
#[ignore = "daily"]
fn live_upper_roof_overrides_saved_sky_until_removal_is_durable() {
    let assets = std::path::PathBuf::from(std::env::var_os("HORIZON_TEST_RESOURCES").unwrap());
    let registry = horizon_world::level::data::load_registry(&assets).unwrap();
    let facts = crate::blocks::BlockFacts::load(&assets, &registry).unwrap();
    let tables = Arc::new(LightTables::load(&assets, &registry, &facts).unwrap());
    let (_, biomes) = resources();
    let properties = crate::assets::Assets::load(&assets).unwrap().properties;
    let seed = 147;
    let mut lower = test_window(256.into());
    lower.settings.spacing = 4096;
    let upper = Window {
        origin: 896.into(),
        ..lower.clone()
    };
    let root = tempfile::tempdir().unwrap();
    Store::create(root.path(), seed, &lower).unwrap();
    let open = |window: &Window| {
        let t = Terrain::new(
            seed,
            window.origin.clone(),
            &registry,
            &biomes,
            &window.settings,
        )
        .unwrap();
        Store::open(
            root.path(),
            seed,
            window,
            Arc::new(t),
            tables.clone(),
            properties.clone(),
        )
        .unwrap()
    };
    let context = || BackendContext {
        registry: &registry,
        biomes: &biomes,
        tables: None,
        shape: SHAPE,
    };
    let receiver = open(&lower);
    let owner = open(&upper);
    // The receiver ends at global Y=703. The upper owner's first block
    // at Y=704 must affect its light without becoming receiver geometry.
    let roof_y = 704 - 896;
    let section = (704 - 256) / 16;
    let top_sky = |boundary: &Arc<crate::chunk::sky_frame::SkyFrame>| {
        let mut received = empty_column(0, 0);
        received.sky_frame = Some(boundary.clone());
        let mut region = [[None; 3]; 3];
        region[1][1] = Some(&received);
        let lights = crate::light::light_chunk(&region, &tables, true);
        crate::light::apply_lighting(&mut received, lights);
        received.light(8, 703 - 256, 8) >> 4
    };
    let mut column = empty_column(0, 0);
    let stone = registry.default_state("minecraft:stone").unwrap().0;
    for x in 0..16 {
        for z in 0..16 {
            column.set(x, roof_y, z, stone);
        }
    }
    let write = |store: &Store, column: &Chunk| {
        store
            .write(
                "region",
                &[((0, 0), BackendRecord::Chunk(column, context(), None))],
            )
            .unwrap();
    };
    // The lower disk had an open sky before the upper change.
    let initial = receiver.project_sky((0, 0), &registry, vec![]).unwrap();
    assert_eq!(initial.above(8, 8), Some(0));
    assert_eq!(top_sky(&initial), 15);
    let index = column.section_index(roof_y).unwrap();
    let mut live = |state: u32, open: bool| {
        column.set(8, roof_y, 8, state);
        let boundary = receiver
            .project_sky(
                (0, 0),
                &registry,
                vec![(section, column.sections[index].clone())],
            )
            .unwrap();
        assert_eq!(boundary.above(8, 8).is_some(), open);
        // Ordinary glass is clear to direct light but shelters the player.
        assert!(!boundary.admits_rain(8, 8));
        assert_eq!(boundary.above(9, 8), None);
        assert_eq!(top_sky(&boundary) == 15, open);
    };
    live(stone, false);
    live(registry.default_state("minecraft:glass").unwrap().0, true);
    live(
        registry.default_state("minecraft:tinted_glass").unwrap().0,
        false,
    );
    let slab = registry
        .id_by_properties(
            "minecraft:oak_slab",
            &[("type", "bottom"), ("waterlogged", "true")],
        )
        .unwrap()
        .0;
    live(slab, false);
    live(stone, false);
    write(&owner, &column);
    drop(owner);
    let stored = receiver.project_sky((0, 0), &registry, vec![]).unwrap();
    assert_eq!(stored.above(8, 8), None);
    assert!(top_sky(&stored) < 15);

    // Mining the saved upper section down to air immediately opens the lane.
    let cleared = empty_column(0, 0);
    let live_clear = receiver
        .project_sky(
            (0, 0),
            &registry,
            vec![(section, cleared.sections[index].clone())],
        )
        .unwrap();
    assert_eq!(live_clear.above(8, 8), Some(0));
    assert!(live_clear.admits_rain(8, 8));
    assert_eq!(top_sky(&live_clear), 15);
    assert_eq!(stored.above(8, 8), None); // an in-flight snapshot remains immutable
    write(&open(&upper), &cleared);
    drop(receiver);
    let fresh = open(&lower);
    let BackendChunk::Chunk(chunk) = fresh.load_chunk(0, 0, &context()).unwrap().unwrap() else {
        panic!("expected native terrain")
    };
    assert_eq!(chunk.max_y(), 448);
    let boundary = chunk.sky_frame.unwrap();
    assert_eq!(boundary.above(8, 8), Some(0));
    assert_eq!(top_sky(&boundary), 15);
}
