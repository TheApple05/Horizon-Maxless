//! `LevelChunk.registerTickContainerInLevel`: a chunk's block and fluid tick
//! containers are registered when it becomes a full chunk, before a command
//! can reach it. Water placed in a newly loaded chunk of a frozen level,
//! before the level's next world tick, keeps its flow tick
//! (tools/test_frozen_first_tick_water_parity.py measures the same on
//! vanilla 26.3: it flows 5 ticks after placement).
use super::*;
use horizon_client::chunk::Chunk;
use horizon_core::position::ChunkPos;
use std::sync::Arc;

fn game(resources: &mut Option<std::sync::Arc<Resources>>) -> Game<'_> {
    let root = std::path::PathBuf::from(
        std::env::var_os("HORIZON_TEST_RESOURCES")
            .expect("set HORIZON_TEST_RESOURCES to prepared resources"),
    );
    let settings = Settings::default();
    let loaded = load_resources(
        horizon_assets::resource_source::ResourceRoot::directory(root.clone()),
        Vec::new(),
        None,
        &root,
        &settings,
        std::time::Instant::now(),
        false,
        crate::game::execution_role::ExecutionRole::IntegratedServer,
        &Progress::new(),
        &mut |_, _| unreachable!(),
    )
    .unwrap();
    let mut options = Options::parse(std::iter::empty()).unwrap().unwrap();
    options.resources = root.clone();
    options.execution_role = execution_role::ExecutionRole::IntegratedServer;
    let res = resources.insert(loaded.resources);
    let mut game = Game::new(
        res,
        loaded.pack,
        loaded.gui.unwrap(),
        options,
        settings,
        Audio::silent(&horizon_assets::resource_source::ResourceSource::directory(
            root.clone(),
        )),
        None,
    )
    .unwrap();
    game.build_registries();
    game.set_allow_commands(true);
    game
}

/// The fluid ticks queued in chunk `key`, or None when the chunk has no
/// fluid tick container.
fn fluid_ticks(game: &Game<'_>, key: (i32, i32)) -> Option<usize> {
    game.block_ticks
        .fluids
        .chunk(ChunkPos::new(key.0, key.1))
        .map(|c| c.count())
}

#[test]
#[ignore = "daily"]
fn maxless_bubble_currents_rejoin_without_polling_or_replacing_a_pending_tick() {
    use horizon_client::maxless::SHAPE;
    use horizon_core::{
        position::BlockPos,
        ticks::{SavedTick, TickPriority, TickTypeId},
    };

    let mut resources = None;
    let mut game = game(&mut resources);
    let registry = game.pack.assets.registry;
    let column = registry.default_state("minecraft:bubble_column").unwrap();
    let water = registry.default_state("minecraft:water").unwrap();
    let sand = registry.default_state("minecraft:soul_sand").unwrap();
    let stone = registry.default_state("minecraft:stone").unwrap();
    let key = (-1, 1);
    let mut chunk = Chunk::with_layout(key.0, key.1, SHAPE.column());
    // The join at -32 covers an extension, a pending activation, a
    // consistent current, a removed source and a solid obstruction.
    for (x, lower, upper) in [
        (-14, column, water),
        (-13, sand, water),
        (-12, column, column),
        (-11, stone, column),
        (-10, column, stone),
        (-9, column, water),
    ] {
        chunk.set(x, -33, 21, lower.0);
        chunk.set(x, -32, 21, upper.0);
    }
    let pending = SavedTick {
        kind: TickTypeId(u32::from(game.res.behaviours().block(water).0)),
        pos: BlockPos::new(-13, -32, 21),
        delay: 13,
        priority: TickPriority::High,
    };
    let driver = SavedTick {
        kind: TickTypeId(u32::from(game.res.behaviours().block(column).0)),
        pos: BlockPos::new(-9, -33, 21),
        delay: 5,
        priority: TickPriority::Normal,
    };
    chunk.saved = Some(Arc::new(horizon_client::chunk::ChunkExtras {
        block_ticks: vec![pending, driver],
        ..Default::default()
    }));
    let bottom = BlockPos::new(-8, SHAPE.min_y, 21);
    for y in bottom.y..bottom.y + 4 {
        chunk.set(bottom.x, y, bottom.z, column.0);
    }
    game.world.shape = SHAPE;
    game.world.vertical_window = true;
    game.world.chunks.insert(key, Arc::new(chunk));
    game.register_chunk_ticks(key);
    let pos = ChunkPos::new(key.0, key.1);
    let saved = game.block_ticks.blocks.chunk(pos).unwrap().pack(0);
    assert_eq!(saved.len(), 4);
    assert_eq!(&saved[..2], &[pending, driver]);
    for (x, block) in [(-14, water), (-11, column)] {
        let target = BlockPos::new(x, -32, 21);
        let kind = TickTypeId(u32::from(game.res.behaviours().block(block).0));
        assert!(
            saved
                .iter()
                .any(|t| t.pos == target && t.kind == kind && t.delay == 0)
        );
    }
    // A tick on the first visible bubble must not drain the entire shaft.
    game.with_level(|b, level, ticks| b.scheduled_block_tick(level, ticks, bottom));
    assert_eq!(game.world.block(bottom.x, bottom.y + 2, bottom.z), column);
    assert_eq!(game.block_ticks.blocks.chunk(pos).unwrap().count(), 4);
    game.world.vertical_window = false;
    game.with_level(|b, level, ticks| b.scheduled_block_tick(level, ticks, bottom));
    assert_eq!(game.world.block(bottom.x, bottom.y + 2, bottom.z), water);
}

#[test]
#[ignore = "daily"]
fn maxless_only_dependent_ticks_wait_for_a_hidden_support_or_destination() {
    use horizon_client::{maxless::SHAPE, motion::PlayerMotion};
    use horizon_core::{
        geometry::Vec3,
        position::BlockPos,
        ticks::{SavedTick, TickPriority, TickTypeId},
    };

    let mut resources = None;
    let mut game = game(&mut resources);
    game.world.shape = SHAPE;
    game.world.vertical_window = true;
    game.player = Some(PlayerMotion::new(game.motion, Vec3::new(8.5, 100.0, 8.5)).unwrap());
    let registry = game.pack.assets.registry;
    let mut chunk = Chunk::with_layout(0, 0, SHAPE.column());
    chunk.lit = true;
    let mut scheduled = Vec::new();
    for (x, y, name, property) in [
        (1, 447, "dropper", Some(("facing", "up"))),
        (2, -192, "dispenser", Some(("facing", "down"))),
        (3, -192, "crafter", Some(("orientation", "down_east"))),
        (4, -192, "sand", None),
        (5, -192, "scaffolding", None),
        (6, -192, "cactus", None),
        (7, 447, "pale_hanging_moss", None),
        (8, 447, "brain_coral_block", None),
        // No destination or support is hidden for these two ticks.
        (9, 447, "dropper", Some(("facing", "east"))),
        (10, -191, "sand", None),
    ] {
        let state = registry
            .resolve(&horizon_world::chunk::BlockState {
                name: format!("minecraft:{name}"),
                properties: property
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect(),
            })
            .unwrap();
        chunk.set(x, y, 8, state.0);
        scheduled.push(SavedTick {
            pos: BlockPos::new(x, y, 8),
            kind: TickTypeId(u32::from(game.res.behaviours().block(state).0)),
            delay: 1,
            priority: TickPriority::High,
        });
    }
    chunk.set(
        10,
        -192,
        8,
        registry.default_state("minecraft:stone").unwrap().0,
    );
    chunk.saved = Some(Arc::new(horizon_client::chunk::ChunkExtras {
        block_ticks: scheduled.clone(),
        ..Default::default()
    }));
    for x in -2..=2 {
        for z in -2..=2 {
            if (x, z) != (0, 0) {
                let mut other = Chunk::with_layout(x, z, SHAPE.column());
                other.lit = true;
                game.world.chunks.insert((x, z), Arc::new(other));
            }
        }
    }
    game.world.chunks.insert((0, 0), Arc::new(chunk));
    game.sync_tick_chunks();
    game.update_chunk_tickets();
    let key = ChunkPos::new(0, 0);
    // Registration keeps the saved records pending until the chunk becomes
    // ticking. Run the same unpack step that precedes scheduled work in play.
    game.world.game_time += 1;
    game.start_ticking_chunks();
    assert_eq!(
        game.block_ticks.blocks.chunk(key).unwrap().queued().len(),
        scheduled.len()
    );
    for _ in 0..8 {
        game.tick_scheduled().unwrap();
        game.world.game_time += 1;
    }
    let queue = game.block_ticks.blocks.chunk(key).unwrap();
    let pending = queue.pack(game.world.game_time);
    assert_eq!(pending.len(), 8, "{pending:?}");
    assert_eq!(queue.deferred().len(), 8);
    for (tick, expected) in pending.iter().zip(scheduled) {
        assert_eq!(tick.pos, expected.pos);
        assert_eq!(tick.kind, expected.kind);
        assert_eq!(tick.priority, expected.priority);
        assert!(tick.delay <= 0);
    }
}

#[test]
#[ignore = "daily"]
fn maxless_water_and_lava_resume_at_both_edges_after_a_window_save() {
    use horizon_client::maxless::{SHAPE, Window, storage::Store, terrain::Terrain};
    use horizon_client::motion::PlayerMotion;
    use horizon_client::save::SaveDir;
    use horizon_core::{geometry::Vec3, position::BlockPos};
    use horizon_world::fluid::FluidKind;

    let mut resources = None;
    let mut game = game(&mut resources);
    game.world.shape = SHAPE;
    game.world.vertical_window = true;
    game.player = Some(PlayerMotion::new(game.motion, Vec3::new(8.5, 106.0, 8.5)).unwrap());
    let key = (0, 0);
    for x in -2..=2 {
        for z in -2..=2 {
            let mut chunk = Chunk::with_layout(x, z, SHAPE.column());
            chunk.lit = true;
            game.world.chunks.insert((x, z), Arc::new(chunk));
        }
    }
    game.sync_tick_chunks();
    game.update_chunk_tickets();
    let registry = game.pack.assets.registry;
    let glass = registry.default_state("minecraft:glass").unwrap();
    let water = registry.default_state("minecraft:water").unwrap();
    let lava = registry.default_state("minecraft:lava").unwrap();
    // At origin 1024 the water source is Y841 and the last visible row is Y832.
    for (x, source) in [(4, water), (11, lava)] {
        for y in -192..=-183 {
            for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                game.world.set(x + dx, y, 8 + dz, glass).unwrap();
            }
        }
        game.world.set(x, -183, 8, source).unwrap();
        game.with_level(|b, level, ticks| {
            b.scheduled_fluid_tick(level, ticks, BlockPos::new(x, -183, 8))
        });
    }
    for _ in 0..350 {
        game.world.game_time += 1;
        game.tick_scheduled().unwrap();
    }
    for (x, kind) in [(4, FluidKind::FlowingWater), (11, FluidKind::FlowingLava)] {
        let falling = game.world.block(x, -192, 8);
        assert_eq!(game.res.behaviours().fluid_kind(falling), kind);
        // A pending tick at the ceiling must not drain a stream whose
        // supplying row is temporarily invisible.
        game.world.set(x, 447, 8, falling).unwrap();
        game.with_level(|b, level, ticks| {
            b.scheduled_fluid_tick(level, ticks, BlockPos::new(x, 447, 8))
        });
        assert_eq!(game.world.block(x, 447, 8), falling);
    }
    assert_eq!(
        fluid_ticks(&game, key),
        Some(0),
        "no polling at either edge"
    );

    let dir = tempfile::tempdir().unwrap();
    let mut window = Window::new(horizon_client::maxless::Settings {
        spacing: 4096,
        ..Default::default()
    })
    .unwrap();
    window.origin = 1024.into();
    let seed = 671233;
    Store::create(dir.path(), seed, &window).unwrap();
    let open = |game: &Game<'_>, window: &Window| {
        let terrain = Terrain::new(
            seed,
            window.origin.clone(),
            registry,
            world_biomes!(game),
            &window.settings,
        )
        .unwrap();
        let store = Store::open(
            dir.path(),
            seed,
            window,
            Arc::new(terrain),
            game.pack.context.light.clone(),
            game.pack.assets.properties.clone(),
        )
        .unwrap();
        let mut save =
            SaveDir::with_backend(window.auxiliary_dir(dir.path()), SHAPE, Arc::new(store));
        save.enable_trusted_fluid_load();
        save.tables
            .get_or_init(|| Arc::new(horizon_client::save::SaveTables::new(&game.pack.assets)));
        save
    };
    let save = open(&game, &window);
    let snapshot = game.with_entities([&game.world.chunks[&key]]);
    assert_eq!(snapshot[0].saved.as_ref().unwrap().fluid_ticks.len(), 4);
    save.save(&snapshot, registry, world_biomes!(game)).unwrap();
    save.flush_durable().unwrap();
    drop(save);

    for origin in [896, 1152] {
        window.origin = origin.into();
        let mut loaded = open(&game, &window)
            .load(0, 0, registry, world_biomes!(game))
            .unwrap();
        let edge_y = if origin == 896 { -64 } else { 319 };
        let restored = &loaded.saved.as_ref().unwrap().fluid_ticks;
        assert_eq!(restored.len(), 2, "saved fluid ticks at origin {origin}");
        assert!(restored.iter().all(|tick| tick.pos.y == edge_y));
        loaded.lit = true;
        if origin == 1152 {
            // One stream still has a supply, the other has dried up.
            loaded.set(4, 320, 8, water.0);
            loaded.set(11, 320, 8, game.world.air.0);
        }
        game.world.chunks.remove(&key);
        game.sync_tick_chunks();
        game.world.chunks.insert(key, Arc::new(loaded));
        game.sync_tick_chunks();
        assert_eq!(fluid_ticks(&game, key), Some(2));
        game.world.game_time += 1;
        game.start_ticking_chunks();
        game.tick_scheduled().unwrap();
        let kind = |x, y| game.res.behaviours().fluid_kind(game.world.block(x, y, 8));
        if origin == 896 {
            assert_eq!(
                kind(4, -65),
                FluidKind::FlowingWater,
                "automatic flow into Y831"
            );
            assert_eq!(kind(11, -65), FluidKind::FlowingLava);
        } else {
            assert_eq!(kind(4, 318), FluidKind::FlowingWater);
            assert_eq!(kind(11, 319), FluidKind::Empty);
        }
    }
}

/// A chunk that becomes resident is registered with both tick schedulers by
/// the time the next command runs, with no world tick in between.
#[test]
#[ignore = "daily"]
fn water_placed_before_the_first_world_tick_keeps_its_flow_tick() {
    let mut game_resources = None;
    let mut game = game(&mut game_resources);
    let key = (80, 80);
    // Queue the ticket without a load barrier: the test supplies the worker result below.
    assert!(game.streaming.set_forced(key.0, key.1, true));
    // The streaming worker's chunk, made resident as `streaming.update` does.
    game.world
        .chunks
        .insert(key, Arc::new(Chunk::empty(key.0, key.1)));
    assert_eq!(fluid_ticks(&game, key), None, "not registered yet");
    let time = game.world.game_time;
    game.update_world();
    assert!(
        game.world.chunks.contains_key(&key),
        "the chunk stays loaded"
    );
    assert_eq!(game.world.game_time, time, "no world tick ran");
    assert!(game.run_command("setblock 1283 100 1283 stone"));
    assert!(game.run_command("setblock 1283 101 1283 water"));
    assert_eq!(
        fluid_ticks(&game, key),
        Some(1),
        "the water's flow tick is queued"
    );
    assert!(
        game.block_ticks
            .blocks
            .chunk(ChunkPos::new(key.0, key.1))
            .is_some(),
        "the block tick container too"
    );
}

/// Registration takes a chunk's saved ticks with their saved delays (they
/// count down from the first world tick that unpacks them, as before), runs
/// no world tick and draws nothing from the level random, and a second
/// `update_world` registers nothing again.
#[test]
#[ignore = "daily"]
fn early_registration_keeps_saved_ticks_and_ticks_nothing() {
    use horizon_core::random::RandomSource;
    use horizon_core::ticks::{SavedTick, TickPriority, TickTypeId};
    let mut game_resources = None;
    let mut game = game(&mut game_resources);
    let key = (80, 80);
    // Queue the ticket without a load barrier: the test supplies the worker result below.
    assert!(game.streaming.set_forced(key.0, key.1, true));
    let saved = SavedTick {
        kind: TickTypeId(horizon_world::fluid::FluidKind::Water.tick_id()),
        pos: horizon_core::position::BlockPos::new(1285, 101, 1285),
        delay: 3,
        priority: TickPriority::Normal,
    };
    let mut chunk = Chunk::empty(key.0, key.1);
    chunk.saved = Some(Arc::new(horizon_client::chunk::ChunkExtras {
        fluid_ticks: vec![saved],
        ..Default::default()
    }));
    game.world.chunks.insert(key, Arc::new(chunk));
    let time = game.world.game_time;
    let random = game.world.random.clone().next_long();
    game.update_world();
    game.update_world();
    assert_eq!(game.world.game_time, time, "no world tick ran");
    assert_eq!(
        game.world.random.clone().next_long(),
        random,
        "no level random draw"
    );
    let ticks = game
        .block_ticks
        .fluids
        .chunk(horizon_core::position::ChunkPos::new(key.0, key.1))
        .expect("registered");
    assert_eq!(
        ticks.pack(time),
        vec![saved],
        "the saved tick, its delay unchanged"
    );
    let extras = game.world.chunks[&key].saved.clone().unwrap();
    assert!(
        extras.fluid_ticks.is_empty(),
        "the scheduler holds the saved tick now"
    );
}

/// `ServerLevel.startTickingChunk` unpacks a chunk's saved ticks at the
/// game time it starts ticking (`unpackTicks(getGameTime())`; Horizon reads
/// it as `game_time - 1` inside the world tick). Registering the chunk
/// earlier, in `update_world`, leaves that unpack where it was: a saved block
/// tick with delay 2 and a saved fluid tick with delay 3, registered at game
/// time T, trigger at T - 1 + 2 and T - 1 + 3 once the chunk starts ticking.
#[test]
#[ignore = "daily"]
fn saved_block_and_fluid_ticks_unpack_when_the_chunk_starts_ticking() {
    use horizon_core::ticks::{SavedTick, TickPriority, TickTypeId};
    let mut game_resources = None;
    let mut game = game(&mut game_resources);
    let key = (80, 80);
    // Queue the ticket without a load barrier: the test supplies the worker result below.
    assert!(game.streaming.set_forced(key.0, key.1, true));
    let at = |y| horizon_core::position::BlockPos::new(1285, y, 1285);
    let block = SavedTick {
        kind: TickTypeId(1),
        pos: at(100),
        delay: 2,
        priority: TickPriority::Normal,
    };
    let fluid = SavedTick {
        kind: TickTypeId(horizon_world::fluid::FluidKind::Water.tick_id()),
        pos: at(101),
        delay: 3,
        priority: TickPriority::Normal,
    };
    let mut chunk = Chunk::empty(key.0, key.1);
    chunk.saved = Some(Arc::new(horizon_client::chunk::ChunkExtras {
        block_ticks: vec![block],
        fluid_ticks: vec![fluid],
        ..Default::default()
    }));
    // `ticking_chunk`: a lit chunk whose 3x3 neighbours are loaded.
    chunk.lit = true;
    for dx in -1..=1 {
        for dz in -1..=1 {
            if (dx, dz) != (0, 0) {
                let (x, z) = (key.0 + dx, key.1 + dz);
                game.world
                    .chunks
                    .insert((x, z), Arc::new(Chunk::empty(x, z)));
            }
        }
    }
    game.world.chunks.insert(key, Arc::new(chunk));
    game.world.game_time = 500;
    game.update_world();
    game.update_chunk_tickets();
    assert!(
        super::ticking_chunk(&game.world, key.0, key.1),
        "a ticking chunk"
    );
    assert!(
        game.tickets.levels().loaded_ticking(key.0, key.1),
        "a ticking ticket level"
    );
    let pos = ChunkPos::new(key.0, key.1);
    assert_eq!(
        game.block_ticks.blocks.chunk(pos).unwrap().pack(500),
        vec![block],
        "waiting"
    );
    game.start_ticking_chunks();
    let triggers = |ticks: &horizon_core::ticks::ChunkTicks| {
        ticks
            .queued()
            .iter()
            .map(|t| (t.pos, t.trigger_tick))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        triggers(game.block_ticks.blocks.chunk(pos).unwrap()),
        vec![(at(100), 501)]
    );
    assert_eq!(
        triggers(game.block_ticks.fluids.chunk(pos).unwrap()),
        vec![(at(101), 502)]
    );
}

/// The unload route saves a chunk's queued ticks before its queue goes
/// (`with_entities` -> `attach_save_data`, then the removal), and the chunk
/// loaded back from that save gets them again. Registering twice, or a chunk
/// that left and came back before `update_world`, queues nothing twice.
#[test]
#[ignore = "daily"]
fn an_unloaded_chunk_saves_its_ticks_and_a_reloaded_one_gets_them_back() {
    let mut game_resources = None;
    let mut game = game(&mut game_resources);
    let key = (80, 80);
    let pos = ChunkPos::new(key.0, key.1);
    // Queue the ticket without a load barrier: the test supplies the worker result below.
    assert!(game.streaming.set_forced(key.0, key.1, true));
    game.world
        .chunks
        .insert(key, Arc::new(Chunk::empty(key.0, key.1)));
    game.update_world();
    assert!(game.run_command("setblock 1283 100 1283 stone"));
    assert!(game.run_command("setblock 1283 101 1283 water"));
    assert_eq!(fluid_ticks(&game, key), Some(1));
    // Left and back before the next update_world: the same queue, once.
    let resident = game.world.chunks.remove(&key).unwrap();
    game.world.chunks.insert(key, resident);
    game.update_world();
    game.update_world();
    assert_eq!(fluid_ticks(&game, key), Some(1), "no second registration");
    // The save an unloaded chunk is written with.
    let mut saved = (*game.world.chunks[&key]).clone();
    game.attach_save_data(&mut saved);
    let ticks = saved.saved.as_deref().unwrap().fluid_ticks.clone();
    assert_eq!(ticks.len(), 1, "the water's tick goes into the save");
    assert_eq!(
        ticks[0].pos,
        horizon_core::position::BlockPos::new(1283, 101, 1283)
    );
    assert_eq!(ticks[0].delay, 5, "saved relative to the save time");
    // Unloaded: the queue goes with the chunk.
    game.world.chunks.remove(&key);
    game.update_world();
    assert!(
        game.block_ticks.fluids.chunk(pos).is_none(),
        "dropped after the save"
    );
    // Loaded back from that save.
    game.world.chunks.insert(key, Arc::new(saved));
    game.update_world();
    assert_eq!(
        game.block_ticks
            .fluids
            .chunk(pos)
            .unwrap()
            .pack(game.world.game_time),
        ticks
    );
}

/// A chunk's inhabited time leaves `world.inhabited` with the chunk, after the save it is
/// unloaded with took it, and the chunk loaded back from that save reads it again (#21355).
#[test]
#[ignore = "daily"]
fn an_unloaded_chunk_drops_its_inhabited_time_and_a_reloaded_one_reads_it_back() {
    let mut game_resources = None;
    let mut game = game(&mut game_resources);
    let key = (80, 80);
    assert!(game.streaming.set_forced(key.0, key.1, true));
    game.world
        .chunks
        .insert(key, Arc::new(Chunk::empty(key.0, key.1)));
    game.update_world();
    game.world.inhabited.insert(key, 1234);
    let mut saved = (*game.world.chunks[&key]).clone();
    game.attach_save_data(&mut saved);
    game.world.chunks.remove(&key);
    game.update_world();
    assert!(
        !game.world.inhabited.contains_key(&key),
        "the entry goes with the chunk"
    );
    game.world.chunks.insert(key, Arc::new(saved));
    game.update_world();
    assert_eq!(game.world.inhabited.get(&key), Some(&1234));
}
