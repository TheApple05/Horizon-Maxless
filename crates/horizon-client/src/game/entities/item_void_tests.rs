//! `Entity.checkBelowWorld`: a dropped item is discarded below its level's
//! floor minus 64, so the Nether and the End lose one at y = -64 while the
//! Overworld keeps it down to y = -128.
use super::{Dim, Game};
use crate::game::game_tests::tests::server_game;
use horizon_client::chunk::Chunk;
use horizon_client::items::ItemStack;
use horizon_client::maxless::{SHAPE, Window, storage::Store, terrain::Terrain};
use horizon_client::motion::PlayerMotion;
use horizon_core::geometry::Vec3;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[test]
#[ignore = "daily"]
fn items_fall_to_each_dimensions_own_void_floor() {
    let mut resources = None;
    let mut game = server_game(&mut resources);
    game.player = Some(PlayerMotion::new(game.motion, Vec3::new(8.5, 70.0, 8.5)).unwrap());
    for x in -2..=2 {
        for z in -2..=2 {
            game.world
                .chunks
                .insert((x, z), Arc::new(Chunk::empty(x, z)));
        }
    }
    game.update_chunk_tickets();
    assert!(game.entity_ticking_area()(8, 8));
    let keys: HashSet<(i32, i32)> = [(0, 0)].into();
    for (dim, floor) in [
        (Dim::Overworld, -128.0),
        (Dim::Nether, -64.0),
        (Dim::End, -64.0),
    ] {
        game.dim = dim;
        game.world.shape = dim.shape();
        for (y, survives) in [(floor + 0.5, true), (floor - 0.5, false)] {
            game.dropped.clear();
            game.spawn_item(
                ItemStack::new("minecraft:stone", 1),
                [8.5, y, 8.5],
                [0.0, 0.0, 0.0],
                0,
            );
            game.ticked_entities_through = u32::MAX;
            game.tick_items();
            assert_eq!(
                !game.dropped.is_empty(),
                survives,
                "{dim:?}: an item at y {y}, against the floor {floor}"
            );
            let mut saved = HashMap::new();
            game.save_every_entity(&keys, &mut saved);
            assert_eq!(
                saved.values().map(Vec::len).sum::<usize>() > 0,
                survives,
                "{dim:?}: an item at y {y} in the save"
            );
        }
    }
}

fn window_game(resources: &mut Option<Arc<super::Resources>>) -> Game<'_> {
    let mut game = server_game(resources);
    game.world.shape = SHAPE;
    game.world.vertical_window = true;
    game.player = Some(PlayerMotion::new(game.motion, Vec3::new(8.5, 100.0, 8.5)).unwrap());
    for x in -2..=2 {
        for z in -2..=2 {
            let chunk = Chunk::with_layout(x, z, SHAPE.column());
            game.world.chunks.insert((x, z), Arc::new(chunk));
            game.block_ticks
                .add_empty_chunk(horizon_core::position::ChunkPos::new(x, z))
                .unwrap();
        }
    }
    game.update_chunk_tickets();
    assert!(game.entity_ticking_area()(8, 8));
    game.ticked_entities_through = u32::MAX;
    game
}

fn open_window(
    game: &Game<'_>,
    dir: &std::path::Path,
    window: &Window,
) -> horizon_client::save::SaveDir {
    let terrain = Terrain::new(
        game.level.seed,
        window.origin.clone(),
        game.pack.assets.registry,
        world_biomes!(game),
        &window.settings,
    )
    .unwrap();
    let store = Store::open(
        dir,
        game.level.seed,
        window,
        Arc::new(terrain),
        game.pack.context.light.clone(),
        game.pack.assets.properties.clone(),
    )
    .unwrap();
    horizon_client::save::SaveDir::with_backend(window.auxiliary_dir(dir), SHAPE, Arc::new(store))
}

fn retire_at_896(game: &mut Game<'_>, dir: &std::path::Path) -> Window {
    let mut window = Window::new(Default::default()).unwrap();
    window.origin = 896.into();
    Store::create(dir, game.level.seed, &window).unwrap();
    let save = open_window(game, dir, &window);
    save.save_entities(game.entity_chunks(&HashSet::from([(0, 0)]), true))
        .unwrap();
    save.flush_durable().unwrap();
    window
}

#[test]
#[ignore = "daily"]
fn maxless_drops_pause_at_both_faces_survive_restart_and_land_once() {
    let mut resources = None;
    let mut game = window_game(&mut resources);
    let dir = tempfile::tempdir().unwrap();
    let keys = HashSet::from([(0, 0)]);
    let mut ids = Vec::new();
    for (item, x, y, speed) in [
        ("minecraft:diamond", 4.5, -191.5, -1.0),
        ("minecraft:emerald", 12.5, 447.5, 1.0),
    ] {
        let id = game
            .spawn_item(ItemStack::new(item, 13), [x, y, 8.5], [0.0, speed, 0.0], 8)
            .unwrap();
        ids.push(game.uuid_for(id));
    }
    let snapshot = |game: &Game<'_>| {
        let mut states = game
            .dropped
            .iter()
            .map(|item| {
                (
                    item.position,
                    item.velocity,
                    item.age,
                    item.pickup_delay,
                    item.stack.item.clone(),
                    item.stack.count,
                )
            })
            .collect::<Vec<_>>();
        states.sort_by(|a, b| a.0.x.total_cmp(&b.0.x));
        states
    };
    game.tick_items();
    let held = snapshot(&game);
    assert_eq!(held.len(), 2);
    assert_eq!((held[0].0.y, held[1].0.y), (-192.0, 447.75));
    assert!(held[0].1.y < 0.0 && held[1].1.y > 0.0);
    for _ in 0..145 {
        game.tick_items();
    }
    assert_eq!(
        snapshot(&game),
        held,
        "the waiting time must not age either stack"
    );

    // Retire the writer and the live entities. A restart in the same
    // window must not need an in-memory flag to keep the two drops paused.
    let mut window = retire_at_896(&mut game, dir.path());
    assert!(game.dropped.is_empty());
    let saved = open_window(&game, dir.path(), &window)
        .try_load_entities(0, 0)
        .unwrap();
    game.world.queue_entity_nbt((0, 0), saved);
    game.spawn_loaded_entities();
    game.tick_items();
    assert_eq!(snapshot(&game), held);
    let _ = game.entity_chunks(&keys, true);

    // An adjacent physical cap at either face must still stop the first
    // resumed move. The two newly active windows see one stack apiece.
    let bedrock = game
        .pack
        .assets
        .registry
        .default_state("minecraft:bedrock")
        .unwrap();
    for (i, origin, block, y) in [(0, 768, -65, -64.0), (1, 1024, 320, 319.75)] {
        window.origin = origin.into();
        let saved = open_window(&game, dir.path(), &window)
            .try_load_entities(0, 0)
            .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(horizon_client::entity_nbt::uuid(&saved[0]), Some(ids[i]));
        game.world.queue_entity_nbt((0, 0), saved);
        game.spawn_loaded_entities();
        let x = held[i].0.x as i32;
        game.world.set(x, block, 8, bedrock).unwrap();
        game.tick_items();
        assert_eq!(game.dropped.len(), 1);
        let drop = &game.dropped[0];
        assert_eq!(drop.stack.count, 13);
        assert_eq!(drop.position.y, y);
        assert_eq!(drop.age, held[i].2 + 1);
        assert_eq!(drop.on_ground, i == 0);
        let _ = game.entity_chunks(&keys, true);
    }
}

#[test]
#[ignore = "daily"]
fn maxless_stand_orb_pig_and_falling_sand_wait_for_the_adjacent_platform() {
    use horizon_client::entities::{ArmorStand, ExperienceOrb};
    use horizon_client::join_seq::JoinSeq;
    use horizon_client::mobs::Mob;

    let mut resources = None;
    let mut game = window_game(&mut resources);
    game.options.dedicated = Some(Vec::new());
    let sand = game
        .pack
        .assets
        .registry
        .default_state("minecraft:sand")
        .unwrap();
    assert!(game.spawn_falling_block(
        game.dim.id(),
        sand,
        [1.5, -191.5, 8.5],
        [0.0, -1.0, 0.0],
        mod_api::Falling::default(),
    ));
    // Vanilla turns an old falling block outside the world into an item.
    // A reachable platform in the next window must still get the block.
    game.falling.update(0, |block| block.age = 100);
    let down = Vec3::new(0.0, -1.0, 0.0);
    game.next_entity += 1;
    game.orbs.push(ExperienceOrb::new(
        game.next_entity,
        Vec3::new(4.5, -191.5, 8.5),
        down,
        7,
    ));
    game.next_entity += 1;
    let mut stand = ArmorStand::new(game.next_entity, Vec3::new(8.5, -191.5, 8.5), 0.0);
    stand.velocity = down;
    game.armor_stands.push(stand);
    game.next_entity += 1;
    let pig = game.res.mob_types().get("minecraft:pig").unwrap().clone();
    let mut mob = Mob::new(game.next_entity, pig, Vec3::new(12.5, -191.5, 8.5), 0.0);
    mob.velocity = down;
    mob.persistent = true;
    game.mobs.push(mob);

    let tick = |game: &mut Game<'_>| {
        game.ordered.announced = JoinSeq::MAX;
        game.begin_ordered_ticks();
        game.finish_ordered_ticks().unwrap();
        game.tick_armor_stands().unwrap();
        game.tick_creature_entities().unwrap();
    };
    for _ in 0..5 {
        tick(&mut game);
    }
    assert_eq!(game.falling[0].age, 101);
    assert_eq!(game.orbs[0].age, 1);
    assert!(game.dropped.is_empty());
    for (pos, speed) in [
        (game.falling[0].position, game.falling[0].velocity),
        (game.orbs[0].position, game.orbs[0].velocity),
        (game.armor_stands[0].position, game.armor_stands[0].velocity),
        (game.mobs[0].position, game.mobs[0].velocity),
    ] {
        assert_eq!(pos.y, -192.0);
        assert!(speed.y < 0.0, "the window is not a landing");
    }

    let dir = tempfile::tempdir().unwrap();
    let mut window = retire_at_896(&mut game, dir.path());
    // A flight to Y 740 brings the Y 703 platform into the new window.
    window.origin = 640.into();
    let saved = open_window(&game, dir.path(), &window)
        .try_load_entities(0, 0)
        .unwrap();
    assert_eq!(saved.len(), 4);
    let stone = game
        .pack
        .assets
        .registry
        .default_state("minecraft:stone")
        .unwrap();
    for x in 0..16 {
        game.world.set(x, 63, 8, stone).unwrap();
    }
    game.world.queue_entity_nbt((0, 0), saved);
    game.spawn_loaded_entities();
    tick(&mut game);
    assert!(game.falling.is_empty() && game.dropped.is_empty());
    assert_eq!(game.world.block(1, 64, 8), sand);
    assert_eq!(game.orbs[0].position.y, 64.0);
    assert_eq!(game.armor_stands[0].position.y, 64.0);
    assert_eq!(game.mobs[0].position.y, 64.0);
}
