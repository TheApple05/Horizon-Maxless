//! A `tp` inside a level to chunks not lit yet holds the player (their client's moves are ignored,
//! `Guest::landing`) until the chunks are lit; however the hold ends, the moves are heard again (#15727).
use crate::game::{Dim, Game, lan::LanHost, lan::LanSettings, maxless_game::Trip as Destination};
use horizon_client::{
    chunk::Chunk,
    lan::{Joined, NetConfig, Out, PlayerSender, guest::Guest, hub::HubConfig},
    maxless::Window,
};
use horizon_core::geometry::Vec3;
use horizon_protocol::packets::configuration::ClientInformation;
use std::sync::{Arc, atomic::AtomicI32, mpsc};

pub(super) const CONN: u32 = 7;
const FAR: f64 = 96_000.5;

fn light(game: &mut Game<'_>, around: i32) {
    for x in around - 2..=around + 2 {
        for z in around - 2..=around + 2 {
            game.streaming
                .insert_remote(&mut game.world, Chunk::empty(x, z));
        }
    }
}

/// A server with one guest standing on lit land at the origin.
pub(super) fn server<'a>(
    resources: &'a mut Option<Arc<crate::game::Resources>>,
) -> (Game<'a>, mpsc::Receiver<Out>) {
    let mut game = crate::game::game_tests::tests::server_game(resources);
    light(&mut game, 0);
    game.lan_host(
        LanSettings {
            port: 0,
            guest_commands: true,
            force_game_mode: false,
        },
        NetConfig {
            listen: false,
            announce: false,
            ..NetConfig::loopback(0, String::new(), 2)
        },
        HubConfig {
            default_game_mode: 0,
            guest_commands: true,
            force_game_mode: false,
            hardcore: false,
            view_distance: 2,
            simulation_distance: 2,
            dimension: "minecraft:overworld".into(),
            allow_flight: false,
            seed: 0,
            max_players: 2,
            integrated: false,
            levels: Default::default(),
            level_seeds: Default::default(),
        },
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let mut guest = Guest::new(
        Joined {
            conn: CONN,
            uuid: 77,
            name: "Alice".into(),
            properties: Vec::new(),
            info: ClientInformation::new(2),
            brand: "test".into(),
            sender: PlayerSender::new(tx, Arc::default()),
            latency: Arc::new(AtomicI32::new(0)),
            address: "127.0.0.1:7".parse().unwrap(),
            expected: false,
        },
        CONN as i32,
        [0.5, 100.0, 0.5],
        2,
    );
    guest.dimension = "minecraft:overworld".into();
    guest.placed = true;
    guest.loaded = true;
    guest.load_timeout = 0;
    guest.health = 20.0;
    game.lan.as_mut().unwrap().hub.guests.push(guest);
    (game, rx)
}

fn landing(host: &LanHost) -> bool {
    host.hub.guests[0].landing
}

#[test]
#[ignore = "daily"]
fn a_hold_ignores_the_clients_moves_until_a_tp_to_lit_land_replaces_it() {
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = [FAR, 150.0, FAR]);
    game.hold_for_chunks(CONN, Vec3::new(FAR, 150.0, FAR));
    game.tick_server_travel();
    assert!(
        landing(game.lan.as_ref().unwrap()),
        "held while the far chunks are not lit"
    );
    // A second `tp`, to land that is lit, ends the wait: the moves are heard again.
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = [0.5, 100.0, 0.5]);
    game.hold_for_chunks(CONN, Vec3::new(0.5, 100.0, 0.5));
    game.tick_server_travel();
    assert!(!game.on_server_trip(CONN));
    assert!(
        !landing(game.lan.as_ref().unwrap()),
        "no hold left, so no moves ignored"
    );
}

#[test]
#[ignore = "daily"]
fn a_hold_ended_by_a_trip_elsewhere_hears_the_client_again() {
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = [FAR, 150.0, FAR]);
    game.hold_for_chunks(CONN, Vec3::new(FAR, 150.0, FAR));
    game.tick_server_travel();
    assert!(landing(game.lan.as_ref().unwrap()));
    // What a death, a respawn or a `tp` to another level does to the trip waiting for the player.
    game.server_trips.retain(|t| !t.is(CONN));
    game.tick_server_travel();
    assert!(!landing(game.lan.as_ref().unwrap()));
}

#[test]
#[ignore = "daily"]
fn a_lit_command_destination_finishes_the_staged_credits_return() {
    let mut resources = None;
    let (mut game, rx) = server(&mut resources);
    let far = [FAR, 150.0, FAR];
    game.lan.as_mut().unwrap().hub.begin_credits_respawn(0, far);
    game.hold_for_chunks(CONN, Vec3::new(FAR, 150.0, FAR));
    game.tick_server_travel();
    assert!(game.on_server_trip(CONN));
    let at = [2.5, 108.0, 3.5];
    game.as_guest(CONN, |g| {
        g.teleport_to(
            crate::game::commands::Target::Player,
            at,
            None,
            false,
            false,
        )
    })
    .unwrap();
    game.tick_server_travel();
    assert!(!game.on_server_trip(CONN));
    let guest = &game.lan.as_ref().unwrap().hub.guests[0];
    assert!(!guest.credits_pending && !guest.landing);
    assert_eq!(guest.position, at);
    assert_credits_arrival(&rx, at);
}

fn assert_credits_arrival(rx: &mpsc::Receiver<Out>, at: [f64; 3]) {
    use horizon_protocol::packets::play::Clientbound as C;
    let mut packets = rx.try_iter().filter_map(|out| {
        let Out::Packet(body) = out else {
            return None;
        };
        let mut r = horizon_protocol::buf::Reader::new(&body);
        match C::decode(r.varint().unwrap(), r.rest()).ok()? {
            p @ (C::Respawn(_) | C::PlayerPosition(_)) => Some(p),
            _ => None,
        }
    });
    assert!(matches!(packets.next(), Some(C::Respawn(p)) if p.keep == 1));
    let Some(C::PlayerPosition(p)) = packets.next() else {
        panic!("the respawn must position the player");
    };
    assert_eq!((p.position, p.relatives), (at, 0));
    assert!(packets.next().is_none());
}

// Another player climbs past the upper recenter threshold while this
// player's destination is loading. Supply the assigned window directly.
fn shift_pending_maxless_guest(game: &mut Game<'_>) {
    assert!(game.on_server_trip(CONN));
    game.level.maxless.as_mut().unwrap().origin = 128.into();
    game.place_maxless_guest(
        CONN,
        Dim::Overworld,
        Destination {
            origin: 128.into(),
            position: [FAR, 42.0, FAR],
            rotation: None,
        },
        Some(-128),
    )
    .unwrap();
    game.tick_server_travel();
    assert!(game.on_server_trip(CONN));
    assert!(landing(game.lan.as_ref().unwrap()));
}

#[test]
#[ignore = "daily"]
fn maxless_rebase_keeps_pending_respawn_checks_and_spawn_searches() {
    use horizon_client::world_spawn::PlayerSpawnFinder;
    let mut resources = None;
    for forced in [Some(true), Some(false), None] {
        let (mut game, _rx) = server(&mut resources);
        let pos = [FAR as i32, 170, FAR as i32];
        game.level.maxless = Some(Window::new(Default::default()).unwrap());
        game.level.world_spawn = Some(pos);
        assert!(game.ui.rules.set_string("respawn_radius", "0"));
        game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
            g.dead = true;
            g.health = 0.0;
            g.maxless_origin = Some(0.into());
            g.maxless_respawn_origin = forced.map(|_| 0.into());
            g.respawn_elsewhere = forced.map(|f| (Dim::Overworld.id().into(), pos, 93.0, 12.0, f));
        });
        game.guest_respawn(CONN);
        game.tick_server_travel();
        if forced.is_none() {
            // A previous pass can leave a candidate tied to the old window.
            game.server_trips[0].finder = Some(PlayerSpawnFinder::new(pos, 64, |_| 0));
        }
        shift_pending_maxless_guest(&mut game);
        light(&mut game, pos[0] >> 4);
        if forced.is_none() {
            // The suggestion itself is obstructed. Only a fresh search in
            // this window places the feet on top of the obstruction.
            let stone = game
                .pack
                .assets
                .registry
                .default_state("minecraft:stone")
                .unwrap();
            game.world.set(pos[0], 42, pos[2], stone).unwrap();
        }
        game.tick_server_travel();
        assert!(!game.on_server_trip(CONN));
        let guest = &game.lan.as_ref().unwrap().hub.guests[0];
        assert!(!guest.landing);
        match forced {
            Some(true) => {
                assert_eq!(guest.position, [FAR, 42.1, FAR]);
                assert_eq!([guest.yaw, guest.pitch], [93.0, 12.0]);
                assert_eq!(
                    game.maxless_spawn_projection(CONN, false),
                    Some((Dim::Overworld, -128))
                );
            }
            Some(false) => {
                assert!(guest.respawn_elsewhere.is_none(), "missing bed was checked");
                assert!(game.maxless_placement_pending(CONN), "fallback queued");
            }
            None => assert_eq!(guest.position, [FAR, 43.0, FAR]),
        }
    }
}

#[test]
#[ignore = "daily"]
fn maxless_rebase_resolves_the_portal_near_the_projected_exit() {
    use horizon_core::position::BlockPos;
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.level.maxless = Some(Window::new(Default::default()).unwrap());
    let mut plan = game.portal_plan(
        BlockPos::new(0, 100, 0),
        Vec3::new(0.5, 100.0, 0.5),
        0.6,
        1.8,
        true,
    );
    let far = FAR as i32;
    plan.dim = Dim::Overworld;
    plan.approximate = BlockPos::new(far, 170, far);
    game.start_server_trip_in_frame(CONN, Dim::Overworld, Some(plan), false, None);
    shift_pending_maxless_guest(&mut game);
    light(&mut game, far >> 4);
    let portal = game
        .pack
        .assets
        .registry
        .default_state("minecraft:nether_portal")
        .unwrap();
    // The stale local coordinate names a different exit. The approximate
    // target at 42 is also not the actual portal floor at 40.
    for y in [40, 170] {
        game.world.set(far, y, far, portal).unwrap();
    }
    game.arrive_server_trips();
    assert!(!game.on_server_trip(CONN));
    let guest = &game.lan.as_ref().unwrap().hub.guests[0];
    assert!(!guest.landing);
    assert_eq!(guest.position[1], 40.0);
}

#[test]
#[ignore = "daily"]
fn maxless_rebase_delays_the_credits_position_even_when_a_command_replaces_it() {
    use super::RespawnConfig;
    let mut resources = None;
    for replace in [false, true] {
        let (mut game, rx) = server(&mut resources);
        game.level.maxless = Some(Window::new(Default::default()).unwrap());
        let point = RespawnConfig::forced(Dim::Overworld, [FAR as i32, 170, FAR as i32], 0.0, 0.0);
        game.start_server_trip_in_frame(
            CONN,
            Dim::Overworld,
            None,
            true,
            Some(Vec3::new(FAR, 170.0, FAR)),
        );
        game.trip_respawn(CONN, Some(point));
        game.tick_server_travel();
        shift_pending_maxless_guest(&mut game);
        let expected = if replace {
            let position = [2.5, 108.0, 3.5];
            game.place_maxless_guest(
                CONN,
                Dim::Overworld,
                Destination {
                    origin: 128.into(),
                    position,
                    rotation: None,
                },
                None,
            )
            .unwrap();
            position
        } else {
            light(&mut game, (FAR as i32) >> 4);
            [FAR, 42.1, FAR]
        };
        game.tick_server_travel();
        assert!(!game.on_server_trip(CONN));
        let guest = &game.lan.as_ref().unwrap().hub.guests[0];
        assert!(!guest.credits_pending && !guest.landing);
        assert_eq!(guest.position, expected);
        assert_credits_arrival(&rx, expected);
    }
}

#[test]
#[ignore = "daily"]
fn maxless_credits_return_from_a_missing_bed_waits_for_the_world_spawn_window() {
    use super::RespawnConfig;
    let mut resources = None;
    let (mut game, rx) = server(&mut resources);
    let mut window = Window::new(Default::default()).unwrap();
    window.origin = (1_i32 << 20).into();
    game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
        g.maxless_origin = Some(window.origin.clone());
    });
    game.level.maxless = Some(window);
    game.level.world_spawn = Some([0, 80, 0]);
    assert!(game.ui.rules.set_string("respawn_radius", "0"));
    let bed = RespawnConfig::wrapped(Dim::Overworld, [0, 100, 0], 0.0, false);
    game.as_guest(CONN, |g| g.record_respawn_point(Some(bed)))
        .unwrap();
    game.start_server_trip_in_frame(
        CONN,
        Dim::Overworld,
        None,
        true,
        Some(Vec3::new(0.5, 100.0, 0.5)),
    );
    game.trip_respawn(CONN, Some(bed));
    game.tick_server_travel();
    assert!(game.maxless_placement_pending(CONN));
    assert!(game.lan.as_ref().unwrap().hub.guests[0].credits_pending);

    // Supply the lit world-spawn window. The search lands exactly on its
    // suggestion, but the client in the End has never seen that position.
    game.level.maxless.as_mut().unwrap().origin = 0.into();
    let stone = game
        .pack
        .assets
        .registry
        .default_state("minecraft:stone")
        .unwrap();
    game.world.set(0, 79, 0, stone).unwrap();
    game.tick_maxless().unwrap();
    game.tick_server_travel();
    assert!(!game.on_server_trip(CONN));
    let guest = &game.lan.as_ref().unwrap().hub.guests[0];
    assert!(!guest.credits_pending && !guest.landing);
    assert_eq!(guest.maxless_origin, Some(0.into()));
    assert_credits_arrival(&rx, [0.5, 80.0, 0.5]);
}

#[test]
#[ignore = "daily"]
fn a_hold_places_the_player_once_the_chunks_are_lit() {
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = [FAR, 150.0, FAR]);
    game.hold_for_chunks(CONN, Vec3::new(FAR, 150.0, FAR));
    game.tick_server_travel();
    assert!(landing(game.lan.as_ref().unwrap()));
    light(&mut game, (FAR as i32) >> 4);
    game.tick_server_travel();
    let guest = &game.lan.as_ref().unwrap().hub.guests[0];
    assert!(!game.on_server_trip(CONN));
    assert!(!guest.landing);
    assert_eq!(guest.position, [FAR, 150.0, FAR]);
    // A `tp` inside a level sets no portal cooldown.
    assert_eq!(
        game.lan
            .as_mut()
            .unwrap()
            .play
            .entry(CONN)
            .or_default()
            .portal
            .cooldown,
        0
    );
}

#[derive(Debug, PartialEq)]
enum Placement {
    Hold,
    Rebase(i32),
    Position(i32, [f64; 3]),
}

fn placements(rx: &mpsc::Receiver<Out>) -> Vec<Placement> {
    use horizon_client::lan::hub::maxless::{Change, decode};
    use horizon_protocol::{
        buf::Reader,
        packets::{custom_payload::MAXLESS_ORIGIN_CHANNEL, play::Clientbound as C},
    };
    rx.try_iter()
        .flat_map(|out| match out {
            Out::Packet(body) => vec![body],
            Out::Packets(bodies) => bodies,
            Out::Disconnect(_) => panic!("disconnected during rebase"),
        })
        .filter_map(|body| {
            let mut r = Reader::new(&body);
            match C::decode(r.varint().unwrap(), r.rest()).unwrap() {
                C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL => {
                    let marker = decode(&p.data, Some(&0.into())).unwrap();
                    Some(match marker.change {
                        Change::Hold => Placement::Hold,
                        Change::Rebase => Placement::Rebase(marker.id),
                        other => panic!("unexpected change {other:?}"),
                    })
                }
                C::PlayerPosition(p) => Some(Placement::Position(p.teleport, p.position)),
                _ => None,
            }
        })
        .collect()
}

/// A slow save can leave the destination simulating for several turns
/// before the rider confirms the new frame. An empty passenger list on
/// the wire does not turn the controlled mount into a roaming mob.
#[test]
#[ignore = "daily"]
fn a_maxless_mount_waits_for_its_returning_rider() {
    crate::game::region_teleport_tests::on_server_stack(|| {
        let mut resources = None;
        let dir = tempfile::tempdir().unwrap();
        let (mut game, _rx) = server(&mut resources);
        let _guard = crate::game::world_loading::dimension_facts_test_lock();
        super::maxless_boost_tests::open_maxless(&mut game, dir.path());
        let kind = game.res.mob_types().get("minecraft:happy_ghast").unwrap();
        let (seat, other) = (101, 102);
        for (id, x) in [(seat, 4.5), (other, 12.5)] {
            let mut m =
                horizon_client::mobs::Mob::new(id, kind.clone(), Vec3::new(x, 92.75, 4.5), 0.0);
            m.extra.set_body(Some("minecraft:white_harness".into()));
            m.velocity.y = -0.25;
            game.mobs.push(m);
        }
        let uuid = game.mob_uuid(seat);
        let start = game.mobs[0].position;
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.update_guest(CONN, |g| {
            g.maxless_origin = Some(0.into());
            g.position = [4.5, 96.15, 6.2];
            g.vehicle = Some(seat);
        })
        .unwrap();
        hub.leave_maxless_vehicle(CONN, Some((uuid, uuid)));
        game.update_chunk_tickets();
        assert!(game.entity_ticking_area()(4, 4));
        let pos = |game: &Game<'_>, id| game.mobs.iter().find(|m| m.id == id).unwrap().position;
        for _ in 0..8 {
            game.tick_mobs().unwrap();
        }
        assert_ne!(pos(&game, other).y, start.y);
        assert_eq!(pos(&game, seat), start);
        // A seat that now belongs to another root must not keep either
        // vehicle frozen while the server waits for the original tree.
        let other_uuid = game.mob_uuid(other);
        let before = pos(&game, other);
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .update_guest(CONN, |g| {
                g.saved_vehicle = Some(other_uuid);
            })
            .unwrap();
        game.tick_mobs().unwrap();
        assert!(pos(&game, seat).y < start.y);
        assert_ne!(pos(&game, other), before);
    });
}

/// A failed player write terminates the tick. Shutdown kicks the guests,
/// which ordinarily flushes packets queued before the disconnect reason.
#[test]
#[ignore = "daily"]
fn a_failed_maxless_checkpoint_does_not_send_a_placement_on_disconnect() {
    crate::game::region_teleport_tests::on_server_stack(|| {
        let mut resources = None;
        let dir = tempfile::tempdir().unwrap();
        let (mut game, rx) = server(&mut resources);
        let _guard = crate::game::world_loading::dimension_facts_test_lock();
        super::maxless_boost_tests::open_maxless(&mut game, dir.path());
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.update_guest(CONN, |g| {
            g.maxless_origin = Some(0.into());
            g.position[1] = 31.5;
        })
        .unwrap();
        // A directory in place of the file prevents the durable rename on
        // Windows and Unix, without relying on permissions or a racing lock.
        let file = horizon_client::lan::playerdata::path(dir.path(), 77);
        std::fs::create_dir_all(&file).unwrap();
        std::fs::write(file.join("occupied"), b"fixture").unwrap();
        let err = game.tick_maxless().unwrap_err().to_string();
        assert!(err.contains("is not saved"), "{err}");
        assert!(placements(&rx).is_empty());
        let hub = &mut game.lan.as_mut().unwrap().hub;
        assert_eq!(hub.guest(CONN).unwrap().position[1], 159.5);
        hub.disconnect_all();
        assert!(matches!(rx.try_recv(), Ok(Out::Disconnect(_))));
        assert!(rx.try_recv().is_err());
    });
}

/// A slow save must not give the client time to land in the next window
/// while the server is still writing its airborne checkpoint.
#[test]
#[ignore = "daily"]
fn a_falling_maxless_player_resumes_only_after_the_player_checkpoint() {
    falling_checkpoint(false);
}

#[test]
#[ignore = "daily"]
fn a_watched_maxless_hold_reaches_the_wire_before_the_checkpoint() {
    falling_checkpoint(true);
}

fn falling_checkpoint(watched: bool) {
    use horizon_client::{
        lan::playerdata,
        raw_payloads::{Side, Transport},
        save,
    };
    use horizon_protocol::packets::custom_payload::MAXLESS_ORIGIN_CHANNEL;
    use mod_api::{Hooks, PlayerSaveToFileEvent, ServerHost};
    use std::sync::Mutex;

    struct Probe {
        wire: Arc<Mutex<mpsc::Receiver<Out>>>,
        at_save: Arc<Mutex<Vec<Vec<Placement>>>>,
    }

    #[mod_api::__subscriptions]
    impl Hooks for Probe {
        fn player_save_to_file(
            &self,
            _host: &mut dyn ServerHost,
            event: &mut PlayerSaveToFileEvent<'_>,
        ) {
            if event.player == 77 {
                let sent = placements(&self.wire.lock().unwrap());
                self.at_save.lock().unwrap().push(sent);
            }
        }
    }

    crate::game::region_teleport_tests::on_server_stack(move || {
        let mut resources = None;
        let dir = tempfile::tempdir().unwrap();
        let (mut game, rx) = server(&mut resources);
        let _guard = crate::game::world_loading::dimension_facts_test_lock();
        super::maxless_boost_tests::open_maxless(&mut game, dir.path());
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.update_guest(CONN, |g| g.maxless_origin = Some(0.into()))
            .unwrap();
        // Its completion is delivered before writing the new snapshot,
        // giving us an observation inside the real save without a timer.
        game.player_autosaves
            .enqueue(hub.guest(CONN).unwrap(), &game.world_root);
        hub.update_guest(CONN, |g| g.position[1] = 31.5).unwrap();
        let rx = if watched {
            let transport = Transport::capture(Side::Server).unwrap();
            let accepted: Vec<_> = transport
                .local
                .manifest
                .entries()
                .iter()
                .filter(|e| e.id() == MAXLESS_ORIGIN_CHANNEL)
                .cloned()
                .collect();
            assert_eq!(accepted.len(), 1);
            transport.accept(&accepted).unwrap();
            transport.finish_configuration().unwrap();
            let (tx, wire) = mpsc::channel();
            hub.update_guest(CONN, |g| {
                g.sender = PlayerSender::new_with_payload_transport(tx, Arc::default(), transport);
                // A pending packet watch applies to this sender only. Do
                // not switch on a process-wide watch in parallel tests.
                g.sender.set_staging(true);
            })
            .unwrap();
            wire
        } else {
            rx
        };
        let wire = Arc::new(Mutex::new(rx));
        let at_save = Arc::new(Mutex::new(Vec::new()));
        let probe = Probe {
            wire: wire.clone(),
            at_save: at_save.clone(),
        };
        let mods: mod_api::Mods =
            vec![mod_api::ModEntry::new("maxless_save", Box::new(probe))].into();
        mod_platform::testing::with_mods(mods, || game.tick_maxless().unwrap());

        let observations = at_save.lock().unwrap();
        assert_eq!(observations.len(), 2);
        let at = [0.5, 159.5, 0.5];
        let id = game.lan.as_ref().unwrap().hub.guests[0].teleport_counter;
        let mut expected = vec![];
        if watched {
            assert_eq!(observations[0], [Placement::Hold]);
            expected.push(Placement::Rebase(id));
        } else {
            assert!(observations[0].is_empty());
        }
        assert!(observations[1].is_empty());
        expected.push(Placement::Position(id, at));
        assert_eq!(placements(&wire.lock().unwrap()), expected);
        let mut saved = save::Level::default();
        saved.read_player(&save::read_player_dat(&playerdata::path(dir.path(), 77)).unwrap());
        assert_eq!(saved.maxless_player_origin, Some((-128).into()));
        assert_eq!(saved.position, Some(at));
    });
}

#[test]
#[ignore = "daily"]
fn a_falling_maxless_player_keeps_the_first_move_after_acknowledgment() {
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.hold_for_placement(CONN, Vec3::new(FAR, 159.5, FAR), true);
    let dest = [FAR, 156.5, FAR];
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = dest);
    game.tick_server_travel();
    assert!(landing(game.lan.as_ref().unwrap()));
    light(&mut game, (FAR as i32) >> 4);
    game.tick_server_travel();
    let guest = &game.lan.as_ref().unwrap().hub.guests[0];
    assert!(!guest.landing && !game.on_server_trip(CONN));
    assert_eq!(guest.position, dest);
    assert!(
        guest.awaiting_teleport.is_none(),
        "the rebase already placed the player"
    );
}

#[test]
#[ignore = "daily"]
fn a_hold_follows_the_destination_a_mod_chose() {
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = [FAR, 150.0, FAR]);
    game.hold_for_chunks(CONN, Vec3::new(FAR, 150.0, FAR));
    // A mod redirected the move to another unlit place: the hub put the player there, and the wait is for it.
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = [-FAR, 150.0, 0.5]);
    game.tick_server_travel();
    let trips: Vec<_> = game.server_trips.iter().filter(|t| t.is(CONN)).collect();
    assert_eq!(trips.len(), 1);
    assert_eq!(trips[0].target, Vec3::new(-FAR, 150.0, 0.5));
    // A mod canceled it: the player stays on lit land, so there is nothing to wait for.
    game.lan
        .as_mut()
        .unwrap()
        .hub
        .guests
        .update(0, |g| g.position = [0.5, 100.0, 0.5]);
    game.tick_server_travel();
    game.tick_server_travel();
    assert!(!game.on_server_trip(CONN));
    assert!(!landing(game.lan.as_ref().unwrap()));
}

/// The hub reads the packets the guests queued, as the network tick does.
fn drain_packets(game: &mut Game<'_>) {
    let mut host = game.lan.take().unwrap();
    host.hub.drain_packets(&mut game.server_ctx());
    game.lan = Some(host);
}

#[test]
#[ignore = "daily"]
fn a_command_arrival_holds_movement_until_lit_then_ticks_damage_again() {
    use super::LevelTeleport;
    use horizon_client::lan::guest::InboxItem;
    use horizon_protocol::packets::play::{self, Serverbound as S};

    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    let at = [FAR, 150.0, FAR];
    let chunk = (FAR as i32) >> 4;
    // The client can already stand and move here, but the arrival's full 5x5 is not lit.
    for x in chunk - 1..=chunk + 1 {
        for z in chunk - 1..=chunk + 1 {
            game.streaming
                .insert_remote(&mut game.world, Chunk::empty(x, z));
        }
    }
    // Exercise the queued command arrival without opening a second saved level.
    game.level_teleports.push(LevelTeleport {
        conn: CONN,
        dim: game.dim,
        from: None,
        at,
        rotation: None,
        vehicle: None,
        hurt: None,
    });
    game.run_level_teleports();
    game.tick_server_travel();
    assert!(game.on_server_trip(CONN));
    let id = game.lan.as_ref().unwrap().hub.guests[0].teleport_counter;
    let step = play::MovePlayerPos {
        x: at[0] + 1.0,
        y: at[1],
        z: at[2],
        flags: 0,
    };
    game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
        g.inbox.push_back(InboxItem::Packet(
            S::AcceptTeleportation(play::AcceptTeleportation {
                id,
                x: at[0],
                y: at[1],
                z: at[2],
                yaw: 0.0,
                pitch: 0.0,
            }),
            None,
        ));
        g.inbox
            .push_back(InboxItem::Packet(S::MovePlayerPos(step.clone()), None));
    });
    drain_packets(&mut game);
    assert_eq!(
        game.lan.as_ref().unwrap().hub.guests[0].position,
        at,
        "a pending arrival cannot be left behind"
    );
    assert!(landing(game.lan.as_ref().unwrap()));

    light(&mut game, chunk);
    game.tick_server_travel();
    assert!(!game.on_server_trip(CONN));
    assert!(!landing(game.lan.as_ref().unwrap()));
    // End the preceding client tick's position-packet budget before the next move.
    game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
        g.inbox.push_back(InboxItem::Packet(
            S::ClientTickEnd(horizon_protocol::packets::Empty),
            None,
        ));
        g.inbox
            .push_back(InboxItem::Packet(S::MovePlayerPos(step), None));
    });
    drain_packets(&mut game);
    assert_eq!(
        game.lan.as_ref().unwrap().hub.guests[0].position,
        [at[0] + 1.0, at[1], at[2]]
    );

    let hit = |game: &mut Game<'_>| game.mob_hits_player(6.0, at, "minecraft:player_attack");
    assert_eq!(game.as_guest(CONN, hit), Some(true));
    let health = game.lan.as_ref().unwrap().hub.guests[0].health;
    for _ in 0..20 {
        game.tick_guests();
    }
    assert_eq!(game.as_guest(CONN, hit), Some(true));
    assert!(
        game.lan.as_ref().unwrap().hub.guests[0].health < health,
        "the same melee hit hurts again after its cooldown"
    );
}

#[test]
#[ignore = "daily"]
fn a_cross_level_tp_stops_the_item_in_use() {
    use super::LevelTeleport;
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    // A use in progress (`LivingEntity.useItem`): the guest is eating.
    assert_eq!(
        game.as_guest(CONN, |g| {
            g.using = Some((0, 0));
            g.using.is_some()
        }),
        Some(true)
    );
    // A command that sends them into another level: `ServerPlayer.teleport`'s
    // cross-dimension branch, after `triggerDimensionChangeTriggers`.
    game.level_teleports.push(LevelTeleport {
        conn: CONN,
        dim: crate::game::Dim::Nether,
        from: None,
        at: [8.5, 64.0, 8.5],
        rotation: None,
        vehicle: None,
        hurt: None,
    });
    game.run_level_teleports();
    assert!(
        game.as_guest(CONN, |g| g.using.is_none()).unwrap_or(false),
        "the use ends with the dimension change"
    );
}

#[test]
#[ignore = "daily"]
fn a_cross_level_tp_wakes_the_sleeper_it_moves() {
    use super::LevelTeleport;
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    // Asleep in a bed: `ServerPlayer.teleportTo`'s `stopSleepInBed(true, true)`.
    game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
        g.bed = Some([4, 100, 4]);
        g.sleeping = true;
        g.sleep_timer = 100;
    });
    game.level_teleports.push(LevelTeleport {
        conn: CONN,
        dim: crate::game::Dim::Nether,
        from: None,
        at: [8.5, 64.0, 8.5],
        rotation: None,
        vehicle: None,
        hurt: None,
    });
    game.run_level_teleports();
    let g = &game.lan.as_ref().unwrap().hub.guests[0];
    assert_eq!(g.bed, None, "the sleeper is out of bed");
    assert!(!g.sleeping, "and not asleep any more");
    assert_eq!(g.sleep_timer, 0, "a forceful wake-up leaves no fade");
}

#[test]
#[ignore = "daily"]
fn respawn_arrivals_hold_movement_then_resume_damage_and_pickups() {
    use horizon_client::items::ItemStack;
    use horizon_client::lan::guest::InboxItem;
    use horizon_protocol::packets::play::{self, Serverbound as S};

    for personal in [false, true] {
        let mut resources = None;
        let (mut game, _rx) = server(&mut resources);
        let pos = [FAR as i32, 150, FAR as i32];
        let chunk = pos[0] >> 4;
        game.level.world_spawn = Some(pos);
        assert!(game.ui.rules.set_string("respawn_radius", "0"));
        let elsewhere = personal.then(|| (game.dim.id().into(), pos, 93.0, 12.0, true));
        game.lan.as_mut().unwrap().hub.guests.update(0, |guest| {
            guest.dead = true;
            guest.health = 0.0;
            if let Some(elsewhere) = elsewhere {
                guest.respawn_elsewhere = Some(elsewhere);
            }
        });
        // The client can render its immediate surroundings before all 5x5 arrival chunks are lit.
        for x in chunk - 1..=chunk + 1 {
            for z in chunk - 1..=chunk + 1 {
                game.streaming
                    .insert_remote(&mut game.world, Chunk::empty(x, z));
            }
        }
        game.guest_respawn(CONN);
        game.tick_server_travel();
        assert!(game.on_server_trip(CONN));
        assert!(
            landing(game.lan.as_ref().unwrap()),
            "respawn must hold movement while loading"
        );
        let at = game.lan.as_ref().unwrap().hub.guests[0].position;
        game.lan.as_mut().unwrap().hub.guests.update(0, |guest| {
            guest.inbox.push_back(InboxItem::Packet(
                S::PlayerLoaded(horizon_protocol::packets::Empty),
                None,
            ));
            guest.inbox.push_back(InboxItem::Packet(
                S::AcceptTeleportation(play::AcceptTeleportation {
                    id: guest.teleport_counter,
                    x: at[0],
                    y: at[1],
                    z: at[2],
                    yaw: guest.yaw,
                    pitch: guest.pitch,
                }),
                None,
            ));
            guest.inbox.push_back(InboxItem::Packet(
                S::MovePlayerPos(play::MovePlayerPos {
                    x: at[0] + 1.0,
                    y: at[1],
                    z: at[2],
                    flags: 0,
                }),
                None,
            ));
        });
        drain_packets(&mut game);
        assert_eq!(
            game.lan.as_ref().unwrap().hub.guests[0].position,
            at,
            "cannot abandon the respawn destination"
        );
        // A second pass must preserve the respawn search, even if its eventual stand-up spot
        // differs from the original target; it must not turn into an ordinary teleport hold.
        game.tick_server_travel();
        assert!(landing(game.lan.as_ref().unwrap()));
        light(&mut game, chunk);
        game.tick_server_travel();
        assert!(!game.on_server_trip(CONN));
        assert!(!landing(game.lan.as_ref().unwrap()));
        if personal {
            let guest = &game.lan.as_ref().unwrap().hub.guests[0];
            assert_eq!(guest.position, [FAR, 150.1, FAR]);
            assert_eq!([guest.yaw, guest.pitch], [93.0, 12.0]);
        }
        let at = game.lan.as_ref().unwrap().hub.guests[0].position;
        let hit = |game: &mut Game<'_>| game.mob_hits_player(6.0, at, "minecraft:player_attack");
        assert_eq!(game.as_guest(CONN, hit), Some(true));
        let health = game.lan.as_ref().unwrap().hub.guests[0].health;
        game.add_item_entity(ItemStack::new("minecraft:stick", 1), at, Some([0.0; 3]), 0);
        for _ in 0..20 {
            game.tick_guests();
        }
        assert!(game.dropped.is_empty(), "pickups resume after arrival");
        assert!(
            game.lan.as_ref().unwrap().hub.guests[0]
                .inventory
                .iter()
                .flatten()
                .any(|s| &*s.item == "minecraft:stick" && s.count == 1)
        );
        assert_eq!(game.as_guest(CONN, hit), Some(true));
        assert!(
            game.lan.as_ref().unwrap().hub.guests[0].health < health,
            "the damage cooldown must expire"
        );
    }
}

#[test]
#[ignore = "daily"]
fn a_world_spawn_search_keeps_movement_held_between_candidate_chunks() {
    use horizon_client::world_spawn::PlayerSpawnFinder;

    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.level.world_spawn = Some([0, 100, 0]);
    game.world_spawn_trip(CONN, None);
    // A deterministic search starts at (-64, -64), outside the lit 5x5. This is the
    // same search state a previous arrival pass keeps when a candidate is missing.
    game.server_trips[0].finder = Some(PlayerSpawnFinder::new([0, 100, 0], 64, |_| 0));
    for _ in 0..2 {
        game.tick_server_travel();
        assert!(game.on_server_trip(CONN));
        assert!(
            landing(game.lan.as_ref().unwrap()),
            "waiting for another candidate must not release movement"
        );
    }
    // No column has a floor, so after loading the search area it falls back to the
    // original suggestion. The pending search must complete and release movement.
    for x in -4..=4 {
        for z in -4..=4 {
            game.streaming
                .insert_remote(&mut game.world, Chunk::empty(x, z));
        }
    }
    game.tick_server_travel();
    assert!(!game.on_server_trip(CONN));
    assert!(!landing(game.lan.as_ref().unwrap()));
}

/// The wake and the level opening run mod listeners, and one may remove a fake
/// player (`player.remove_fake`): the guest a command moves is found again
/// after them, so the teleport moves the sleeper and not whoever took its
/// index, and a connection that left is skipped instead of read.
#[test]
#[ignore = "daily"]
fn a_cross_level_tp_finds_the_sleeper_again_after_a_listener_removes_a_fake() {
    use super::LevelTeleport;
    use mod_api::{Hooks, ModEntry, PlayerBedLeaveEvent, PlayerRef, ServerHost};
    use std::sync::{Arc, Mutex};

    /// The fake the listener removes, once the test has made it.
    struct Removes(Arc<Mutex<Option<PlayerRef>>>);
    #[mod_api::__subscriptions]
    impl Hooks for Removes {
        fn player_bed_leave(
            &self,
            host: &mut dyn ServerHost,
            _event: &mut PlayerBedLeaveEvent<'_>,
        ) {
            if let Some(fake) = *self.0.lock().unwrap() {
                fake.remove_fake(host);
            }
        }
    }
    let fake = Arc::new(Mutex::new(None));
    let mods: mod_api::Mods =
        vec![ModEntry::new("removes", Box::new(Removes(fake.clone())))].into();
    mod_platform::testing::with_mods(mods, || {
        let mut resources = None;
        let (mut game, _rx) = server(&mut resources);
        // A fake player standing before the sleeper in the guest list, so that
        // removing it moves the sleeper's index.
        let level = game.level(game.dim.id()).unwrap();
        let made = game.fake_player(level, 1234, "machine").unwrap();
        game.lan.as_mut().unwrap().hub.guests.swap(0, 1);
        *fake.lock().unwrap() = Some(made);
        game.lan.as_mut().unwrap().hub.guests.update(1, |g| {
            g.bed = Some([4, 100, 4]);
            g.sleeping = true;
            g.sleep_timer = 100;
        });
        game.level_teleports.push(LevelTeleport {
            conn: CONN,
            dim: crate::game::Dim::Nether,
            from: None,
            at: [8.5, 64.0, 8.5],
            rotation: None,
            vehicle: None,
            hurt: None,
        });
        game.run_level_teleports();
        let guests = &game.lan.as_ref().unwrap().hub.guests;
        assert!(
            guests.iter().all(|g| g.uuid != 1234),
            "the listener's fake is gone"
        );
        let sleeper = guests
            .iter()
            .find(|g| g.conn == CONN)
            .expect("the sleeper is still a guest");
        assert_eq!(
            sleeper.dimension,
            crate::game::Dim::Nether.id(),
            "the sleeper is the one the command moved"
        );
        assert_eq!(sleeper.position, [8.5, 64.0, 8.5]);
    });
}

/// A death with no respawn block, no world spawn and no spawn of its own lands at the one
/// shared fallback (`fallback_spawn`, the End exit's helper), not a second default:
/// the origin column at sea level.
#[test]
#[ignore = "daily"]
fn a_respawn_with_nothing_set_lands_at_the_shared_fallback() {
    use super::RespawnConfig;
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.level.world_spawn = None;
    game.spawn = None;
    let missing = RespawnConfig {
        dim: crate::game::Dim::Overworld,
        pos: [0, 0, 0],
        yaw: 0.0,
        pitch: 0.0,
        forced: false,
    };
    game.respawn_at_world_spawn(CONN, missing);
    let guest = &game.lan.as_ref().unwrap().hub.guests[0];
    assert_eq!(guest.position, [0.5, 64.0, 0.5]);
}

/// A level with no Nether portal, End portal or End gateway state in any palette passes its idle guests by without a
/// look, and a portal block written in it is seen at the next tick, when the guests are looked at again; the guest's
/// portal state is the same either way.
#[test]
#[ignore = "daily"]
fn a_level_without_portal_blocks_passes_idle_guests_by_and_sees_a_portal_written() {
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    let state = |game: &Game<'_>| {
        let host = game.lan.as_ref().unwrap();
        (
            host.play
                .get(&CONN)
                .map(|p| (p.portal.cooldown, p.portal.process.is_some())),
            game.on_server_trip(CONN),
        )
    };
    super::TRAVEL_SKIPPED.set(0);
    game.tick_server_travel();
    assert_eq!(
        super::TRAVEL_SKIPPED.get(),
        1,
        "an idle guest in a level with no portal is passed by"
    );
    assert_eq!(
        state(&game),
        (Some((0, false)), false),
        "and nothing happens to it"
    );
    // A portal block where the guest stands: its palette holds a portal state now, so the guest is looked at again.
    let portal = game
        .pack
        .assets
        .registry
        .default_state("minecraft:nether_portal")
        .unwrap();
    game.world.set(0, 100, 0, portal).unwrap();
    super::TRAVEL_SKIPPED.set(0);
    game.tick_server_travel();
    assert_eq!(
        super::TRAVEL_SKIPPED.get(),
        0,
        "a portal state in a palette: the guest is looked at"
    );
}

/// An End gateway with no exit yet searches for one in the outer End, and the
/// player is put at the tentative destination (the gateway's direction x 1024,
/// y=75) while it searches: that spot may be empty void, so the jump holds the
/// player there and none of their falling moves is heard until the exit lands
/// them. Vanilla resolves the exit before the teleport, so the entity never
/// waits unheld in the void.
#[test]
#[ignore = "daily"]
fn a_gateway_jump_holds_the_player_until_its_exit_is_found() {
    use horizon_client::lan::guest::InboxItem;
    use horizon_protocol::packets::play::{self, Serverbound as S};

    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.dim = crate::game::Dim::End;
    // The hub's own dimension too (`server()` hosts the Overworld): packet
    // draining only hears guests placed in the hub's dimension, so without
    // this the End guest's packets would never be read at all.
    game.lan.as_mut().unwrap().hub.config.dimension = "minecraft:the_end".into();
    game.lan.as_mut().unwrap().hub.guests.update(0, |guest| {
        guest.dimension = "minecraft:the_end".into();
    });
    let len = 3f64.hypot(5.0);
    let want = [3.0 / len * 1024.0, 75.0, 5.0 / len * 1024.0];
    // The chunks the falling step below lands in are loaded, so normal
    // movement validation accepts the step itself.
    let (cx, cz) = ((want[0] as i32) >> 4, (want[2] as i32) >> 4);
    for x in cx - 2..=cx + 2 {
        for z in cz - 2..=cz + 2 {
            game.streaming
                .insert_remote(&mut game.world, Chunk::empty(x, z));
        }
    }
    game.start_gateway_trip(CONN, [3, 64, 5]);
    game.tick_server_travel();
    assert!(game.on_server_trip(CONN), "the jump waits for its exit");
    assert!(
        landing(game.lan.as_ref().unwrap()),
        "the jump holds the player while the search waits"
    );
    let at = game.lan.as_ref().unwrap().hub.guests[0].position;
    assert!(
        (0..3).all(|k| (at[k] - want[k]).abs() < 1e-6),
        "the player waits at the tentative destination {want:?}, at {at:?}"
    );
    // A one-block falling step while held is not heard: the player cannot
    // fall out of the world from a spot with no ground under it yet. Accept
    // the jump's teleport first, so the move is not merely ignored as one
    // sent before the client accepted it.
    let step = [at[0], at[1] - 1.0, at[2]];
    let falling = |guest: &mut Guest| {
        guest.inbox.push_back(InboxItem::Packet(
            S::MovePlayerPos(play::MovePlayerPos {
                x: step[0],
                y: step[1],
                z: step[2],
                flags: 0,
            }),
            None,
        ));
    };
    game.lan.as_mut().unwrap().hub.guests.update(0, |guest| {
        guest.inbox.push_back(InboxItem::Packet(
            S::AcceptTeleportation(play::AcceptTeleportation {
                id: guest.teleport_counter,
                x: at[0],
                y: at[1],
                z: at[2],
                yaw: guest.yaw,
                pitch: guest.pitch,
            }),
            None,
        ));
        falling(guest);
    });
    drain_packets(&mut game);
    let guest = &game.lan.as_ref().unwrap().hub.guests[0];
    assert!(
        guest.awaiting_teleport.is_none(),
        "the accept was processed: the hub is hearing this guest"
    );
    assert_eq!(
        guest.position, at,
        "the held player's move is ignored until the exit lands them"
    );
    // Control: the same step, unheld, is accepted — so the rejection above
    // is the hold, not speed validation or an unread inbox.
    game.server_trips.retain(|t| !t.is(CONN));
    game.lan.as_mut().unwrap().hub.guests.update(0, |guest| {
        guest.landing = false;
        guest.tp_held = false;
        guest.inbox.push_back(InboxItem::Packet(
            S::ClientTickEnd(horizon_protocol::packets::Empty),
            None,
        ));
        falling(guest);
    });
    drain_packets(&mut game);
    assert_eq!(
        game.lan.as_ref().unwrap().hub.guests[0].position,
        step,
        "unheld, the same falling step is accepted"
    );
}

#[test]
#[ignore = "daily"]
fn orphaned_landing_without_a_trip_is_released_on_the_next_travel_tick() {
    let mut resources = None;
    let (mut game, _rx) = server(&mut resources);
    game.lan.as_mut().unwrap().hub.guests.update(0, |g| {
        g.landing = true;
        g.tp_held = false;
    });
    assert!(game.server_trips.is_empty());
    game.tick_server_travel();
    assert!(
        !landing(game.lan.as_ref().unwrap()),
        "an orphaned g.landing with no active server trip must be cleared"
    );
}
