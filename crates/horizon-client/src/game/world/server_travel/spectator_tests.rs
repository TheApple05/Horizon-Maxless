//! A spectator watching through a player who changes level goes with them
//! (`Entity.teleportSpectators` from `ServerPlayer.teleport`) and gets its own
//! view back there (#20693). Daily resource tests, registered in
//! `tools/ci/ignored-tests/daily-horizon-client-{spectators-follow,maxless}.txt`.
use super::Dim;
use crate::game::{
    Game, lan::LanSettings, maxless_game::Trip as Destination,
    native_living_flags::tests::sync_guests, native_passages::tests::packets,
};
use horizon_client::{
    chunk::Chunk,
    lan::{Joined, NetConfig, Out, PlayerSender, guest::Guest, hub::HubConfig},
    maxless::{BigInt, SHAPE, Window, storage::Store},
};
use horizon_protocol::packets::{configuration::ClientInformation, play::Clientbound as C};
use std::sync::{Arc, atomic::AtomicI32, mpsc};

const PLAYER: u32 = 7;
const SPECTATOR: u32 = 8;

fn light(game: &mut Game<'_>, cx: i32, cz: i32) {
    for x in cx - 2..=cx + 2 {
        for z in cz - 2..=cz + 2 {
            game.streaming
                .insert_remote(&mut game.world, Chunk::empty(x, z));
        }
    }
}

fn guest(conn: u32, name: &str, tx: mpsc::Sender<horizon_client::lan::Out>) -> Guest {
    let mut guest = Guest::new(
        Joined {
            conn,
            uuid: u128::from(conn),
            name: name.into(),
            properties: Vec::new(),
            info: ClientInformation::new(2),
            brand: "test".into(),
            sender: PlayerSender::new(tx, Arc::default()),
            latency: Arc::new(AtomicI32::new(0)),
            address: "127.0.0.1:7".parse().unwrap(),
            expected: false,
        },
        conn as i32,
        [0.5, 100.0, 0.5],
        2,
    );
    guest.dimension = "minecraft:overworld".into();
    guest.placed = true;
    guest.loaded = true;
    guest.load_timeout = 0;
    guest.health = 20.0;
    guest
}

/// A server in the Overworld with a survival player and a spectator.
fn with_players(test: impl FnOnce(&mut Game<'_>, &mpsc::Receiver<Out>)) {
    let mut resources = None;
    let mut game = crate::game::game_tests::tests::server_game(&mut resources);
    light(&mut game, 0, 0);
    let config = HubConfig {
        default_game_mode: 0,
        guest_commands: true,
        force_game_mode: false,
        hardcore: false,
        view_distance: 2,
        simulation_distance: 2,
        dimension: "minecraft:overworld".into(),
        allow_flight: false,
        seed: 0,
        max_players: 3,
        integrated: false,
        levels: game.level_shapes,
        level_seeds: game.levels.runtime.seeds(),
    };
    game.lan_host(
        LanSettings {
            port: 0,
            guest_commands: true,
            force_game_mode: false,
        },
        NetConfig {
            listen: false,
            announce: false,
            ..NetConfig::loopback(0, String::new(), 3)
        },
        config,
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel();
    let hub = &mut game.lan.as_mut().unwrap().hub;
    hub.guests.push(guest(PLAYER, "Alice", tx));
    let (tx, rx) = mpsc::channel();
    let mut spectator = guest(SPECTATOR, "Bob", tx);
    spectator.game_mode = horizon_client::lan::guest::SPECTATOR;
    hub.guests.push(spectator);
    test(&mut game, &rx);
}

fn with_watched_player(test: impl FnOnce(&mut Game<'_>)) {
    with_players(|game, _| {
        game.guest_set_camera(1, Some(PLAYER as i32));
        assert!(game.cmds.guest_cameras.contains_key(&SPECTATOR));
        test(game);
    });
}

fn guest_of<'g>(game: &'g Game<'_>, conn: u32) -> &'g Guest {
    let host = game.lan.as_ref().unwrap();
    host.hub.guests.iter().find(|g| g.conn == conn).unwrap()
}

fn watch_in_frame(game: &mut Game<'_>, origin: &BigInt) {
    game.lan.as_mut().unwrap().hub.guests.update_all(|g| {
        g.maxless_origin = Some(origin.clone());
        g.loading = false;
        g.sent_chunks.insert((0, 0));
    });
    game.guest_set_camera(1, Some(PLAYER as i32));
    assert!(guest_of(game, SPECTATOR).watching);
}

fn translate_pair(game: &mut Game<'_>, edge: f64, order: [u32; 2]) {
    let hub = &mut game.lan.as_mut().unwrap().hub;
    hub.guests.update_all(|g| g.position[1] = edge);
    let frame = game.level.maxless.as_mut().unwrap();
    let (origin, y) = frame.recenter(edge).unwrap();
    let delta = i32::try_from(&frame.origin - &origin).unwrap();
    frame.origin.clone_from(&origin);
    for conn in order {
        let mut position = guest_of(game, conn).position;
        position[1] = y;
        game.place_maxless_guest(
            conn,
            Dim::Overworld,
            Destination {
                origin: origin.clone(),
                position,
                rotation: None,
            },
            Some(delta),
        )
        .unwrap();
    }
}

#[test]
#[ignore = "daily"]
fn maxless_spectator_rebinds_only_the_same_visible_player_after_a_rebase() {
    with_players(|game, rx| {
        let mut window = Window::new(Default::default()).unwrap();
        window.origin = BigInt::from(-1) << 330usize;
        game.level.maxless = Some(window.clone());
        watch_in_frame(game, &window.origin);
        assert!(!packets(rx).iter().any(|p| matches!(p, C::SetCamera(_))));
        sync_guests(game);
        game.tick_guest_cameras();
        assert!(
            packets(rx)
                .iter()
                .any(|p| matches!(p, C::SetCamera(c) if c.camera_id == PLAYER as i32))
        );

        // A camera tick can occur before the target's chunk arrives. It must
        // neither end the watch nor send a SetCamera the client would ignore.
        for (edge, order) in [(224.25, [PLAYER, SPECTATOR]), (31.75, [SPECTATOR, PLAYER])] {
            translate_pair(game, edge, order);
            let teleports = guest_of(game, SPECTATOR).teleport_counter;
            game.tick_guest_cameras();
            assert!(guest_of(game, SPECTATOR).watching);
            assert!(!packets(rx).iter().any(|p| matches!(p, C::SetCamera(_))));
            game.lan.as_mut().unwrap().hub.guests.update_all(|g| {
                g.sent_chunks.insert((0, 0));
                if g.conn == PLAYER {
                    g.position[1] += 0.25;
                }
            });
            sync_guests(game);
            game.tick_guest_cameras();
            game.tick_guest_cameras();
            let watcher = guest_of(game, SPECTATOR);
            assert_eq!(watcher.teleport_counter, teleports);
            assert_eq!(watcher.position, guest_of(game, PLAYER).position);
            let order: Vec<_> = packets(rx)
                .into_iter()
                .filter_map(|p| match p {
                    C::AddEntity(e) if e.id == PLAYER as i32 => Some("actor"),
                    C::SetCamera(c) if c.camera_id == PLAYER as i32 => Some("camera"),
                    C::SetCamera(_) => Some("unexpected reset"),
                    _ => None,
                })
                .collect();
            assert_eq!(order, ["actor", "camera"]);
        }

        // Losing visibility while awaiting a new pair must not reveal even
        // the next position, and a later pairing cannot restore the camera.
        translate_pair(game, 224.25, [SPECTATOR, PLAYER]);
        let before = guest_of(game, SPECTATOR).position;
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.set_entity_hidden_from(SPECTATOR.into(), PLAYER.into(), true)
            .unwrap();
        hub.guests.update(0, |g| g.position[1] += 1.0);
        game.tick_guest_cameras();
        assert_eq!(guest_of(game, SPECTATOR).position, before);
        assert!(!guest_of(game, SPECTATOR).watching);
        game.guest_set_camera(1, Some(PLAYER as i32));
        assert_eq!(guest_of(game, SPECTATOR).position, before);
        assert!(!guest_of(game, SPECTATOR).watching);

        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.set_entity_hidden_from(SPECTATOR.into(), PLAYER.into(), false)
            .unwrap();
        game.guest_set_camera(1, Some(PLAYER as i32));
        translate_pair(game, 31.75, [PLAYER, SPECTATOR]);
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.guests.update(1, |g| g.sneaking = true);
        game.tick_guest_cameras();
        assert!(!guest_of(game, SPECTATOR).watching);

        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.guests.update(1, |g| g.sneaking = false);
        game.guest_set_camera(1, Some(PLAYER as i32));
        let jump = Destination {
            origin: window.origin,
            position: [0.5, 70.5, 0.5],
            rotation: None,
        };
        game.place_maxless_guest(SPECTATOR, Dim::Overworld, jump.clone(), None)
            .unwrap();
        let jump_id = guest_of(game, SPECTATOR).teleport_counter;
        game.tick_guest_cameras();
        assert!(!guest_of(game, SPECTATOR).watching);
        assert_eq!(guest_of(game, SPECTATOR).position, jump.position);
        assert_eq!(guest_of(game, SPECTATOR).teleport_counter, jump_id);

        // Another player reusing the network id is not the old camera.
        game.guest_set_camera(1, Some(PLAYER as i32));
        translate_pair(game, 224.25, [SPECTATOR, PLAYER]);
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.guests.update(0, |g| g.uuid += 1000);
        game.tick_guest_cameras();
        assert!(!guest_of(game, SPECTATOR).watching);
    });
}

#[test]
#[ignore = "daily"]
fn maxless_spectator_follows_the_portal_anchor_and_receives_the_public_frame() {
    use horizon_core::{geometry::Vec3, position::BlockPos};
    crate::game::region_teleport_tests::on_server_stack(|| {
        let dir = tempfile::tempdir().unwrap();
        with_players(|game, rx| {
            let _guard = crate::game::world_loading::dimension_facts_test_lock();
            game.world_root = dir.path().to_path_buf();
            game.level_shapes.overworld = SHAPE;
            let mut window = Window::new(Default::default()).unwrap();
            window.origin = BigInt::from(-1) << 330usize;
            Store::create(dir.path(), game.level.seed, &window).unwrap();
            game.level.maxless = Some(window.clone());
            let mut fresh = game.open_level(game.dim).unwrap();
            game.swap_level(&mut fresh);
            drop(fresh);
            game.reset_entity_residency();
            watch_in_frame(game, &window.origin);

            // The spectator is still at the previous tick's position.
            let at = Vec3::new(0.5, -1.25, 0.5);
            let hub = &mut game.lan.as_mut().unwrap().hub;
            hub.guests.update(0, |g| g.position[1] = at.y);
            let plan = game.portal_plan(BlockPos::new(0, -2, 0), at, 0.6, 1.8, false);
            game.start_server_trip(PLAYER, Dim::Nether, Some(plan), false);
            let anchor = &window.origin - 2i32;
            for conn in [PLAYER, SPECTATOR] {
                let g = guest_of(game, conn);
                assert_eq!(g.dimension, Dim::Nether.id());
                assert!(g.maxless_origin.is_none());
                assert_eq!(g.maxless_nether_return.as_ref(), Some(&anchor));
                assert!(g.awaiting_teleport.is_none(), "held until the portal exit");
            }
            assert!(!guest_of(game, SPECTATOR).watching);

            // Supply the common exit, then watch a command return while the
            // primary Overworld is occupied. Both must enter the private slot
            // but advertise only the public Overworld to the clients.
            game.enter_level(Dim::Nether).unwrap();
            game.server_trips.clear();
            let hub = &mut game.lan.as_mut().unwrap().hub;
            for i in 0..2 {
                hub.land(i, [0.5, 64.0, 0.5]);
            }
            let (tx, _rx) = mpsc::channel();
            hub.guests.push(guest(9, "Charlie", tx));
            game.guest_set_camera(1, Some(PLAYER as i32));
            let arrival = Destination {
                origin: -window.origin,
                position: [0.5, 100.25, 0.5],
                rotation: None,
            };
            game.queue_maxless_command(PLAYER, Dim::Nether, arrival.clone());
            game.tick_maxless().unwrap();
            let actor = guest_of(game, PLAYER);
            let watcher = guest_of(game, SPECTATOR);
            assert!(horizon_client::maxless::slot_name(actor.dimension.as_str()));
            assert_eq!(watcher.dimension, actor.dimension);
            assert_eq!(watcher.maxless_origin, actor.maxless_origin);
            assert_eq!(watcher.position, actor.position);
            assert_eq!(
                watcher.maxless_origin.as_ref().unwrap() + watcher.position[1].floor() as i64,
                arrival.origin + 100i32
            );
            assert_eq!(watcher.maxless_nether_return, Some(anchor));
            assert!(!watcher.watching);
            let dimensions: Vec<_> = packets(rx)
                .into_iter()
                .filter_map(|p| match p {
                    C::Respawn(respawn) => Some(respawn.spawn.dimension),
                    _ => None,
                })
                .collect();
            assert_eq!(dimensions, [Dim::Nether.id(), Dim::Overworld.id()]);
        });
    });
}

/// `/execute in minecraft:the_nether run tp Alice 10.5 70 -20.5 90 0`: the
/// spectator is in the Nether at the same point, facing the same way, with
/// its own camera.
#[test]
#[ignore = "daily"]
fn a_spectator_follows_the_player_it_watches_through_a_teleport_into_another_level() {
    with_watched_player(|game| {
        game.level_teleports.push(super::LevelTeleport {
            conn: PLAYER,
            dim: Dim::Nether,
            from: None,
            at: [10.5, 70.0, -20.5],
            rotation: Some([90.0, 0.0]),
            vehicle: None,
            hurt: None,
        });
        game.run_level_teleports();
        let spectator = guest_of(game, SPECTATOR);
        assert_eq!(spectator.dimension, "minecraft:the_nether");
        assert_eq!(spectator.position, [10.5, 70.0, -20.5]);
        assert_eq!(spectator.yaw, 90.0);
        assert!(!game.cmds.guest_cameras.contains_key(&SPECTATOR));
    });
}

/// Through an End portal: the spectator waits with the player and lands
/// where the player lands, on the End's platform.
#[test]
#[ignore = "daily"]
fn a_spectator_lands_where_the_player_it_watches_lands_through_a_portal() {
    with_watched_player(|game| {
        game.start_server_trip(PLAYER, Dim::End, None, false);
        assert_eq!(guest_of(game, SPECTATOR).dimension, "minecraft:the_end");
        assert!(!game.cmds.guest_cameras.contains_key(&SPECTATOR));
        let home = game.dim;
        game.enter_level(Dim::End).unwrap();
        let at = game
            .server_trips
            .iter()
            .find(|trip| trip.conn == PLAYER)
            .unwrap()
            .target;
        light(game, (at.x.floor() as i32) >> 4, (at.z.floor() as i32) >> 4);
        for _ in 0..20 {
            if !game.on_server_trip(PLAYER) && !game.on_server_trip(SPECTATOR) {
                break;
            }
            game.tick_server_travel();
        }
        assert!(
            !game.on_server_trip(SPECTATOR),
            "the spectator never landed"
        );
        assert!(!game.on_server_trip(PLAYER), "the player never landed");
        let player = guest_of(game, PLAYER);
        let (landed, yaw) = (player.position, player.yaw);
        let spectator = guest_of(game, SPECTATOR);
        assert_eq!(spectator.position, landed);
        assert_eq!(spectator.yaw, yaw);
        game.enter_level(home).unwrap();
    });
}
