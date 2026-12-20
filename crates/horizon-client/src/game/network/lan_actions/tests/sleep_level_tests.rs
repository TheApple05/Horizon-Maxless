//! #20803: each level has its own `SleepStatus` (`ServerLevel.sleepStatus`), over
//! `ServerLevel.players` only.

use crate::game::native_sound_refs::tests::packets;
use crate::game::{
    Dim, Game, maxless_game::Trip, native_guest_turn_tests::with_guests,
    native_player_death::tests::new_guest, region_teleport_tests::on_server_stack,
    world_loading::dimension_facts_test_lock,
};
use horizon_client::chunk::Chunk;
use horizon_client::gamerules::Value;
use horizon_client::lan::PlayerSender;
use horizon_client::maxless::{BigInt, SHAPE, Window, storage::Store};
use horizon_protocol::packets::play::Clientbound;
use std::sync::{Arc, atomic::AtomicUsize, mpsc};

/// A guest's overlay (action bar) messages since the last call.
fn overlays(rx: &mpsc::Receiver<horizon_client::lan::Out>) -> usize {
    packets(rx)
        .into_iter()
        .filter(|p| matches!(p, Clientbound::SystemChat(chat) if chat.overlay))
        .count()
}

/// A player in the Overworld sleeps while another is in the Nether, in bed
/// too: the Overworld counts only its own player, so its night is skipped,
/// only its player is told, and only its player is woken.
#[test]
#[ignore = "daily"]
fn a_player_in_another_level_neither_counts_hears_nor_wakes() {
    with_guests(|game| {
        let mut receivers = Vec::new();
        for conn in [12, 13] {
            let (tx, rx) = mpsc::channel();
            game.lan
                .as_mut()
                .unwrap()
                .hub
                .update_guest(conn, |g| {
                    g.sender = PlayerSender::new(tx, Arc::new(AtomicUsize::new(0)));
                    g.dimension = if conn == 12 {
                        "minecraft:overworld"
                    } else {
                        "minecraft:the_nether"
                    }
                    .into();
                    g.bed = Some([5, 64, 5]);
                    g.sleeping = true;
                    g.sleep_timer = 100;
                })
                .unwrap();
            receivers.push(rx);
        }
        assert_eq!(game.dim.id(), "minecraft:overworld");

        // SleepStatus.update over the Overworld's players: one active, asleep 100 ticks.
        assert_eq!(game.sleep_counts(), (1, 1, 1));
        assert!(game.enough_slept());

        // announceSleepStatus: to this level's players only.
        game.announce_sleep_status();
        assert_eq!(overlays(&receivers[0]), 1, "the Overworld's sleeper");
        assert_eq!(overlays(&receivers[1]), 0, "the player in the Nether");

        // wakeUpAllPlayers: this level's players only.
        game.wake_guests();
        let guests = &game.lan.as_ref().unwrap().hub.guests;
        let bed = |uuid: u128| guests.iter().find(|g| g.uuid == uuid).unwrap().bed;
        assert_eq!(bed(12), None, "woken in the Overworld");
        assert_eq!(bed(13), Some([5, 64, 5]), "still asleep in the Nether");
    });
}

/// A fake player's UUID may name a record in another level too: the wake
/// finds the level's own sleeper again by connection, not that record.
#[test]
#[ignore = "daily"]
fn a_record_sharing_the_uuid_in_another_level_is_not_woken_instead() {
    with_guests(|game| {
        for conn in [12, 13] {
            game.lan
                .as_mut()
                .unwrap()
                .hub
                .update_guest(conn, |g| {
                    // The Nether's record comes first in the list.
                    g.dimension = if conn == 12 {
                        "minecraft:the_nether"
                    } else {
                        "minecraft:overworld"
                    }
                    .into();
                    g.uuid = 12;
                    g.bed = Some([5, 64, 5]);
                    g.sleeping = true;
                    g.sleep_timer = 100;
                })
                .unwrap();
        }
        assert_eq!(game.dim.id(), "minecraft:overworld");

        game.wake_guests();
        let guests = &game.lan.as_ref().unwrap().hub.guests;
        let bed = |conn: u32| guests.iter().find(|g| g.conn == conn).unwrap().bed;
        assert_eq!(bed(13), None, "woken in the Overworld");
        assert_eq!(bed(12), Some([5, 64, 5]), "still asleep in the Nether");
    });
}

const HEAD: [i32; 3] = [5, 128, 5];

/// Two real writers. The beds have identical local coordinates, but
/// opposite orientations, so the expected stand-up positions differ.
fn with_maxless_beds(test: impl FnOnce(&mut Game<'_>, Dim) + Send + 'static) {
    on_server_stack(move || {
        let dir = tempfile::tempdir().unwrap();
        with_guests(|game| {
            let _lock = dimension_facts_test_lock();
            game.world_root = dir.path().to_path_buf();
            game.level_shapes.overworld = SHAPE;
            let window = Window::new(Default::default()).unwrap();
            Store::create(dir.path(), game.level.seed, &window).unwrap();
            game.level.maxless = Some(window);
            let mut fresh = game.open_level(Dim::Overworld).unwrap();
            game.swap_level(&mut fresh);
            drop(fresh);
            game.reset_entity_residency();
            let hub = &mut game.lan.as_mut().unwrap().hub;
            for (conn, y) in [(12, 128.0), (13, 1152.0)] {
                hub.update_guest(conn, |g| {
                    g.dimension = Dim::Overworld.id().into();
                    g.position = [5.5, y, 5.5];
                    g.health = 20.0;
                    g.loaded = true;
                    g.load_timeout = 0;
                })
                .unwrap();
            }
            game.tick_maxless().unwrap();
            let upper = Dim::from_name(game.lan.as_ref().unwrap().hub.guest(13).unwrap().dimension);
            assert_ne!(upper, Dim::Overworld);
            assert_eq!(
                game.maxless_frame(upper).unwrap().origin,
                BigInt::from(1024)
            );
            for (dim, facing, foot) in [(upper, "south", 4), (Dim::Overworld, "north", 6)] {
                game.enter_level(dim).unwrap();
                game.world
                    .chunks
                    .insert((0, 0), Arc::new(Chunk::with_layout(0, 0, SHAPE.column())));
                let registry = game.pack.assets.registry;
                let stone = registry.default_state("minecraft:stone").unwrap();
                for x in 3..=7 {
                    for z in 3..=7 {
                        game.world.set(x, 127, z, stone).unwrap();
                    }
                }
                for (part, z) in [("foot", foot), ("head", 5)] {
                    let mut state = registry
                        .state(registry.default_state("minecraft:red_bed").unwrap())
                        .unwrap()
                        .clone();
                    state.properties.insert("facing".into(), facing.into());
                    state.properties.insert("part".into(), part.into());
                    game.world
                        .set(5, 128, z, registry.id(&state).unwrap())
                        .unwrap();
                }
            }
            game.server_trips.clear();
            game.world.day_time = 18_000;
            test(game, upper);
        });
    });
}

fn asleep(game: &mut Game<'_>, conn: u32, ticks: u32) {
    let dim = Dim::from_name(
        game.lan
            .as_ref()
            .unwrap()
            .hub
            .guest(conn)
            .unwrap()
            .dimension,
    );
    game.enter_level(dim).unwrap();
    game.occupy_bed(HEAD);
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .update_guest(conn, |g| {
            g.bed = Some(HEAD);
            g.sleeping = true;
            g.sleep_timer = ticks;
            g.yaw = 0.0;
        })
        .unwrap();
}

fn occupied(game: &Game<'_>, y: i32) -> bool {
    let state = game
        .pack
        .assets
        .registry
        .state(game.world.block(5, y, 5))
        .unwrap();
    assert_eq!(state.name, "minecraft:red_bed");
    state.properties["occupied"] == "true"
}

#[test]
#[ignore = "daily"]
fn maxless_sleep_votes_once_and_wakes_both_windows_at_their_own_beds() {
    with_maxless_beds(|game, upper| {
        let hub = &mut game.lan.as_mut().unwrap().hub;
        let mut other = new_guest(14, 14);
        other.dimension = Dim::Nether.id().into();
        other.bed = Some(HEAD);
        other.sleeping = true;
        other.sleep_timer = 100;
        hub.guests.push(other);
        let receivers = [12, 13, 14].map(|conn| {
            let (tx, rx) = mpsc::channel();
            hub.update_guest(conn, |g| g.sender = PlayerSender::new(tx, Arc::default()))
                .unwrap();
            rx
        });
        game.world.weather.raining = true;
        game.world.weather.thundering = true;
        game.world.weather.settle_levels();
        asleep(game, 13, 100);
        assert_eq!(game.sleep_counts(), (2, 1, 1));
        game.tick_maxless_sleep().unwrap();
        game.tick_maxless_sleep().unwrap();
        assert_eq!(game.dim, upper);
        assert_eq!(game.world.day_time, 18_000);
        assert!(game.world.weather.raining && occupied(game, 128));
        assert_eq!(receivers.each_ref().map(overlays), [1, 1, 0]);

        // A connection holding a view without a placed body neither votes
        // nor hears the status. Spectators can listen without voting.
        game.enter_level(Dim::Overworld).unwrap();
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .update_guest(12, |g| {
                g.placed = false;
                g.held = true;
            })
            .unwrap();
        game.announce_sleep_status();
        assert_eq!(receivers.each_ref().map(overlays), [0, 1, 0]);
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .update_guest(12, |g| {
                g.placed = true;
                g.held = false;
                g.game_mode = horizon_client::lan::guest::SPECTATOR;
            })
            .unwrap();
        assert_eq!(game.sleep_counts(), (1, 1, 1));
        // A mod-ignored player who gets into bed counts as usual.
        let host = game.lan.as_mut().unwrap();
        host.hub.update_guest(12, |g| g.game_mode = 0).unwrap();
        host.sleep_ignored.insert(12);
        assert_eq!(game.sleep_counts(), (1, 1, 1));
        asleep(game, 12, 99);
        assert_eq!(game.sleep_counts(), (2, 2, 1));
        game.tick_maxless_sleep().unwrap();
        assert_eq!(game.world.day_time, 18_000);
        assert_eq!(receivers.each_ref().map(overlays), [1, 1, 0]);
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .update_guest(12, |g| g.sleep_timer = 100)
            .unwrap();
        game.tick_maxless_sleep().unwrap();
        assert_eq!(receivers.each_ref().map(overlays), [0, 0, 0]);
        for (dim, conn, x) in [(Dim::Overworld, 12, 6.5), (upper, 13, 4.5)] {
            game.enter_level(dim).unwrap();
            assert_eq!(game.world.day_time, 24_000);
            assert!(!game.world.weather.raining && !game.world.weather.thundering);
            let g = game.lan.as_ref().unwrap().hub.guest(conn).unwrap();
            assert_eq!(g.position, [x, 128.0, 5.5]);
            assert_eq!(g.sleep_timer, 100);
            assert!(!g.sleeping && g.bed.is_none() && g.woke_from.is_none());
            assert!(!occupied(game, 128));
        }
        assert!(game.player_beds.is_empty());
        assert_eq!(
            game.lan.as_ref().unwrap().hub.guest(14).unwrap().bed,
            Some(HEAD)
        );
        // The mod's ignored player stops voting again on wake. Restore
        // both votes before testing a separate one-of-two threshold.
        assert_eq!(game.sleep_counts(), (1, 0, 0));
        assert!(game.lan.as_mut().unwrap().sleep_ignored.remove(&12));
        assert_eq!(game.sleep_counts(), (2, 0, 0));
        // With the clock and weather locked, 50% deep sleep still gets
        // everyone up, including a shallow sleeper in the other window.
        assert!(
            game.ui
                .rules
                .set("players_sleeping_percentage", Value::Int(50))
        );
        assert!(game.ui.rules.set("advance_time", Value::Bool(false)));
        assert!(game.ui.rules.set("advance_weather", Value::Bool(false)));
        game.world.day_time = 18_000;
        game.world.weather.raining = true;
        asleep(game, 12, 1);
        asleep(game, 13, 100);
        game.tick_maxless_sleep().unwrap();
        assert_eq!(game.sleep_counts(), (2, 0, 0));
        assert_eq!(game.world.day_time, 18_000);
        assert!(game.world.weather.raining);
        assert!(game.player_beds.is_empty());
    });
}

#[test]
#[ignore = "daily"]
fn maxless_sleep_follows_a_moving_bed_and_waits_for_its_column() {
    with_maxless_beds(|game, _| {
        asleep(game, 13, 99);
        game.tick_maxless_sleep().unwrap();
        game.enter_level(Dim::Overworld).unwrap();
        // At Y1412 the second player shares the sleeper's new window.
        game.levels.maxless_trips.insert(
            12,
            Trip {
                origin: BigInt::from(1280),
                position: [5.5, 132.0, 5.5],
                rotation: None,
            },
        );
        game.tick_maxless().unwrap();
        assert!(game.levels.maxless_windows.is_empty());
        assert_eq!(
            game.level.maxless.as_ref().unwrap().origin,
            BigInt::from(1152)
        );
        let head = [5, 0, 5];
        assert_eq!(game.player_beds, [(Dim::Overworld, head)]);
        assert!(
            game.ui
                .rules
                .set("players_sleeping_percentage", Value::Int(50))
        );
        let i = game
            .lan
            .as_ref()
            .unwrap()
            .hub
            .guests
            .connection_index(13)
            .unwrap();
        assert!(game.on_server_trip(13));
        game.guest_sleep_tick(i);
        assert_eq!(game.lan.as_ref().unwrap().hub.guests[i].sleep_timer, 100);
        assert!(!game.tick_sleep());
        assert_eq!(game.lan.as_ref().unwrap().hub.guests[i].bed, Some(head));
        assert_eq!(game.world.day_time, 18_000);

        let restored = game
            .save
            .load(0, 0, game.pack.assets.registry, world_biomes!(game))
            .unwrap();
        game.world.chunks.insert((0, 0), Arc::new(restored));
        game.server_trips.clear();
        assert!(occupied(game, 0));
        assert!(game.tick_sleep());
        game.free_left_beds();
        assert!(!occupied(game, 0));
        assert!(game.player_beds.is_empty());
        assert_eq!(game.world.day_time, 24_000);
        assert_eq!(
            game.lan.as_ref().unwrap().hub.guests[i].position,
            [4.5, 0.0, 5.5]
        );
    });
}
