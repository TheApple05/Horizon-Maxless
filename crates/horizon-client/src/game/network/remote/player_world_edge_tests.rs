//! `Player.tick`'s world edge at the end of the local player's own tick (#17227).
use super::*;
use horizon_protocol::packets::play::{self, Clientbound as C};

// A negotiated join at origin zero, its hold marker, and a continuous
// translation of +128 local blocks to origin -128 (teleport id 1).
const JOIN: &[u8] = &[0, 2, 0, 0, 0, 0, 0, 0];
const HOLD: &[u8] = &[4, 210, 2, 239, 141];
const DESCEND: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 128, 63, 186, 108, 173];

fn commit_descent(game: &mut Game<'_>, at: Vec3) -> Vec3 {
    commit_position(game, Vec3::new(at.x, at.y + 128.0, at.z))
}

fn commit_position(game: &mut Game<'_>, destination: Vec3) -> Vec3 {
    use play::relative::{DELTA_X, DELTA_Y, DELTA_Z};
    game.apply_packet(C::PlayerPosition(play::PlayerPosition {
        teleport: 1,
        position: destination.components(),
        delta: [0.0; 3],
        yaw: game.yaw,
        pitch: game.pitch,
        relatives: DELTA_X | DELTA_Y | DELTA_Z,
    }))
    .unwrap();
    destination
}

/// One player tick from `at` moving with `velocity`, through the entry a client of a
/// server ticks its own player with; reads where it left the player, so a test can tell
/// a clamp that runs after the move from one that runs before it.
fn tick_from(game: &mut Game<'_>, at: Vec3, velocity: Vec3) -> Vec3 {
    light_column(game, at);
    {
        let player = game.player.as_mut().unwrap();
        player.position = at;
        player.velocity = velocity;
    }
    game.tick_remote_player(true, false).unwrap();
    game.player.as_ref().unwrap().position
}

fn spectator(game: &mut Game<'_>) {
    // Player.tick derives noPhysics from the game mode, so no collision pulls
    // the move back and only the tick's own clamp does.
    let mut player = PlayerMotion::new(game.motion, Vec3::new(8.0, 64.0, 8.0)).unwrap();
    player.spectator = true;
    player.flying = true;
    player.ground.on_ground = true;
    game.player = Some(player);
}

#[test]
#[ignore = "daily"]
fn maxless_held_flight_counts_as_input_but_coasting_does_not() {
    with_client_game(|game| {
        let _server = connect(game);
        spectator(game);
        game.receive_maxless_origin(JOIN).unwrap();
        game.focused = true;
        game.settings.max_fps = 120;
        game.settings.inactivity_fps_limit = "afk".into();
        let stale = std::time::Instant::now() - std::time::Duration::from_secs(65);
        game.started = stale;
        for (key, up) in [(KeyCode::ShiftLeft, false), (KeyCode::Space, true)] {
            let at = Vec3::new(8.0, 100.0, 8.0);
            game.last_input = stale;
            game.keys.insert(key);
            let end = tick_from(game, at, Vec3::ZERO);
            assert!(if up { end.y > at.y } else { end.y < at.y });
            assert_eq!(game.framerate_limit(), 120);

            game.keys.remove(&key);
            game.last_input = stale;
            let end = tick_from(game, at, Vec3::new(0.0, -0.45, 0.0));
            assert!(end.y < at.y);
            assert_eq!(game.framerate_limit(), 30);
        }
    });
}

#[test]
#[ignore = "daily"]
fn maxless_descent_waits_for_position_through_a_long_frame_change() {
    use horizon_client::maxless::BigInt;

    with_client_game(|game| {
        let server = connect(game);
        spectator(game);
        // Join at origin zero, then descend through the lower threshold.
        game.receive_maxless_origin(JOIN).unwrap();
        let at = Vec3::new(8.0, 31.9375, 8.0);
        let body = game.player.as_mut().unwrap();
        body.position = at;
        body.velocity.y = -0.225;
        game.previous_position = Vec3::new(8.0, 32.3125, 8.0);
        game.keys.insert(KeyCode::ShiftLeft);
        game.receive_maxless_origin(HOLD).unwrap();

        // Eight seconds of client ticks while the server opens the next frame.
        for elapsed in 0..160 {
            if elapsed == 19 {
                game.receive_maxless_origin(HOLD).unwrap();
            }
            #[cfg(feature = "horizon-extras")]
            assert_eq!(game.maxless_terrain_delayed(), elapsed >= 20);
            game.ticks += 1;
            game.tick_remote_player(true, false).unwrap();
            assert_eq!(game.player.as_ref().unwrap().position, at);
            assert_eq!(game.previous_position, at, "camera repeats the last step");
        }
        // The signed shift is +128 in local space, for a new origin of -128.
        // The marker alone does not commit either half of the coordinate.
        game.receive_maxless_origin(DESCEND).unwrap();
        game.tick_remote_player(true, false).unwrap();
        assert_eq!(game.player.as_ref().unwrap().position, at);
        assert_eq!(game.remote_y_origin(), Some(&BigInt::ZERO));
        #[cfg(feature = "horizon-extras")]
        assert!(game.maxless_terrain_delayed());
        commit_descent(game, at);
        assert!(!game.maxless_motion_held());
        #[cfg(feature = "horizon-extras")]
        assert!(!game.maxless_terrain_delayed());
        let position = game.player.as_ref().unwrap().position;
        assert_eq!(game.remote_y_origin(), Some(&BigInt::from(-128)));
        assert_eq!(position.y - 128.0, at.y);
        assert_eq!(game.previous_position, position);
        game.tick_remote_player(true, false).unwrap();
        // Retained velocity (-0.225) plus held Shift (-0.15 at normal speed).
        let next = game.player.as_ref().unwrap().position.y;
        assert!((next - 159.5625).abs() < 1.0e-6, "next local Y: {next}");
        server.shutdown();
    });
}

#[test]
#[ignore = "daily"]
fn maxless_hold_ignores_a_shulker_lid_until_placement() {
    use crate::game::piston_push::Lid;

    with_client_game(|game| {
        let server = connect(game);
        game.receive_maxless_origin(JOIN).unwrap();
        let at = Vec3::new(8.0, 31.9375, 8.0);
        game.player = Some(PlayerMotion::new(game.motion, at).unwrap());
        let lift = |game: &mut Game<'_>| {
            let area = game.player.as_ref().unwrap().bounds();
            game.lid_push_local(Lid::Box, area, Vec3::new(0.0, 0.25, 0.0));
        };
        game.receive_maxless_origin(HOLD).unwrap();
        lift(game);
        assert_eq!(game.player.as_ref().unwrap().position, at);
        game.receive_maxless_origin(DESCEND).unwrap();
        let destination = commit_descent(game, at);
        lift(game);
        assert_eq!(
            game.player.as_ref().unwrap().position.y,
            destination.y + 0.25
        );
        server.shutdown();
    });
}

#[test]
#[ignore = "daily"]
fn maxless_hold_keeps_the_player_still_while_a_piston_pushes_a_boat() {
    with_pistons_and_boat(|game| {
        let at = game.player.as_ref().unwrap().position;
        let boat_x = game.boats[0].position.x;
        game.yaw = 0.0;
        game.receive_maxless_origin(JOIN).unwrap();
        game.receive_maxless_origin(HOLD).unwrap();
        game.tick_remote().unwrap();
        assert!(
            game.boats[0].position.x > boat_x + 0.4,
            "boat lost its push"
        );
        assert_eq!(game.player.as_ref().unwrap().position, at, "old-frame push");
        assert_eq!(game.previous_position, at);

        game.receive_maxless_origin(DESCEND).unwrap();
        let destination = commit_descent(game, at);
        assert_eq!(game.player.as_ref().unwrap().position, destination);
        game.keys.insert(KeyCode::KeyW);
        game.tick_remote().unwrap();
        assert!(game.player.as_ref().unwrap().position.z > destination.z);
    });
}

#[test]
#[ignore = "daily"]
fn maxless_hold_preserves_a_gliders_velocity_under_an_attached_rocket() {
    use horizon_gameplay::fireworks::Rocket;

    let mut immediate = None;
    for held_ticks in [0, 4] {
        with_client_game(|game| {
            let server = connect(game);
            game.receive_maxless_origin(JOIN).unwrap();
            let start = Vec3::new(8.0, 32.0, 8.0);
            let mut player = PlayerMotion::new(game.motion, start).unwrap();
            player.fall_flying = true;
            player.server_owns_glide = true;
            player.velocity = Vec3::new(0.75, -0.25, 0.0);
            game.player = Some(player);
            (game.yaw, game.pitch) = (0.0, 0.0);
            let mut rocket = Rocket::remote(8, start, Vec3::ZERO);
            rocket.attached_to = Some(game.own_entity_id() as u32);
            game.rockets.push(rocket);
            game.tick_remote().unwrap();
            let player = game.player.as_ref().unwrap();
            let (at, velocity) = (player.position, player.velocity);
            assert!(velocity.z > 0.6, "ordinary flight must receive the boost");

            game.receive_maxless_origin(HOLD).unwrap();
            // Turn while the old rocket is still tracked. Its acceleration
            // points across the retained motion, so a spurious tick is visible.
            game.yaw = 90.0;
            for _ in 0..held_ticks {
                game.tick_remote().unwrap();
                let player = game.player.as_ref().unwrap();
                assert_eq!(player.position, at);
                assert_eq!(player.velocity, velocity, "rocket changed held momentum");
            }
            // Server untracks the old rocket before the frame marker.
            game.apply_packet(C::RemoveEntities(play::RemoveEntities { ids: vec![8] }))
                .unwrap();
            game.receive_maxless_origin(DESCEND).unwrap();
            let destination = commit_descent(game, at);
            assert_eq!(game.player.as_ref().unwrap().position, destination);
            game.tick_remote().unwrap();
            let player = game.player.as_ref().unwrap();
            assert_ne!(player.position, destination, "flight must resume");
            let resumed = (player.position, player.velocity);
            if let Some(control) = immediate {
                assert_eq!(resumed, control, "disk delay changed the first glide step");
            } else {
                immediate = Some(resumed);
            }
            server.shutdown();
        });
    }
}

/// A short reference flight supplies the expected step after a crossing.
/// Inputs can change during a long save and the server can correct a mount
/// before the first local tick, even with the right UUID and pose.
#[test]
#[ignore = "daily"]
fn maxless_remount_preserves_motion_only_for_the_same_driven_ghast() {
    fn board(game: &mut Game<'_>, id: i32, uuid: u128, at: Vec3) {
        let remote = game.remote.as_ref().unwrap();
        let me = remote.entity_id;
        let kind = remote
            .builtin
            .get("minecraft:entity_type")
            .unwrap()
            .id("minecraft:happy_ghast")
            .unwrap();
        game.handle_packet(C::AddEntity(play::AddEntity {
            id,
            uuid,
            kind,
            position: at.components(),
            velocity: [0.0; 3],
            pitch: 0,
            yaw: 0,
            head_yaw: 0,
            data: 0,
        }))
        .unwrap();
        let mob = game.mobs.iter_mut().find(|m| m.id == id as u32).unwrap();
        mob.extra.set_body(Some("minecraft:white_harness".into()));
        game.handle_packet(C::SetPassengers(play::SetPassengers {
            vehicle: id,
            passengers: vec![me],
        }))
        .unwrap();
        assert_eq!(game.driven_mount().unwrap().id, id as u32);
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Flight {
        Continuous,
        Held,
        Released,
        Promoted,
        Replaced,
        Repositioned,
        Teleported,
        Stopped,
    }
    use Flight::*;
    let mut uninterrupted = None;
    for flight in [
        Continuous,
        Held,
        Released,
        Promoted,
        Replaced,
        Repositioned,
        Teleported,
        Stopped,
    ] {
        with_client_game(|game| {
            let server = connect(game);
            game.receive_maxless_origin(JOIN).unwrap();
            let start = Vec3::new(8.0, 28.0, 8.0);
            game.player = Some(PlayerMotion::new(game.motion, start).unwrap());
            board(game, 314, 990, start);
            game.keys.insert(KeyCode::Space);
            for _ in 0..6 {
                game.tick_remote_player(true, false).unwrap();
            }
            let mob = game.driven_mount().unwrap();
            let mut root = mob.position;
            let inertia = mob.velocity.y;
            assert!(inertia > 0.02);
            if flight != Continuous {
                let at = game.player.as_ref().unwrap().position;
                game.receive_maxless_origin(HOLD).unwrap();
                game.handle_packet(C::SetPassengers(play::SetPassengers {
                    vehicle: 314,
                    passengers: Vec::new(),
                }))
                .unwrap();
                game.handle_packet(C::RemoveEntities(play::RemoveEntities { ids: vec![314] }))
                    .unwrap();
                if flight == Released {
                    game.keys.remove(&KeyCode::Space);
                }
                for _ in 0..30 {
                    game.tick_remote_player(true, false).unwrap();
                }
                let mut remount = DESCEND.to_vec();
                remount[0] = 3;
                if flight == Promoted {
                    // The secondary slot becomes primary at the same origin.
                    remount[5..9].fill(0);
                    remount[9..].copy_from_slice(&HOLD[1..]);
                }
                game.receive_maxless_origin(&remount).unwrap();
                let dy = if flight == Promoted { 0.0 } else { 128.0 };
                let placed = commit_position(game, Vec3::new(at.x, at.y + dy, at.z));
                light_column(game, placed);
                for _ in 0..4 {
                    game.tick_remote_player(true, false).unwrap();
                    assert_eq!(game.player.as_ref().unwrap().position, placed);
                }
                root.y += dy;
                if flight == Repositioned {
                    root.y -= 0.25;
                }
                board(game, 315, if flight == Replaced { 991 } else { 990 }, root);
                if flight == Teleported {
                    game.handle_packet(C::TeleportEntity(play::TeleportEntity {
                        id: 315,
                        position: [root.x, root.y - 0.25, root.z],
                        delta: [0.0; 3],
                        yaw: 0.0,
                        pitch: 0.0,
                        relatives: 0,
                        on_ground: false,
                    }))
                    .unwrap();
                    assert_eq!(game.driven_mount().unwrap().position, root);
                }
                if flight == Stopped {
                    game.handle_packet(C::SetEntityMotion(play::SetEntityMotion {
                        id: 315,
                        velocity: [0.0; 3],
                    }))
                    .unwrap();
                }
            }
            game.tick_remote_player(true, false).unwrap();
            let mob = game.driven_mount().unwrap();
            let step = mob.position.y - root.y;
            let check = |expected: f64| {
                assert!(
                    (step - expected).abs() < 1e-10,
                    "{flight:?} {step} vs {expected}"
                );
            };
            match flight {
                Continuous => {
                    assert!(step > inertia);
                    uninterrupted = Some(step);
                }
                Held | Promoted => check(uninterrupted.unwrap()),
                Released => check(inertia),
                Teleported => {
                    assert!(step < 0.0);
                    assert_eq!(mob.velocity.y, 0.0);
                }
                Replaced | Repositioned | Stopped => check(0.0),
            }
            server.shutdown();
        });
    }
}

#[test]
#[ignore = "daily"]
fn a_spectators_move_across_the_world_edge_stops_on_it() {
    with_client_game(|game| {
        let server = connect(game);
        spectator(game);
        // The tick's own move is what the clamp acts on. From 20 blocks inside
        // the edge a slow tick stays inside, and a 40-block tick crosses to
        // 30,000,020 and comes back to the edge. A clamp placed before the
        // motion would let that crossing through and fail the second assert.
        let inside = tick_from(
            game,
            Vec3::new(29_999_980.0, 64.0, 8.0),
            Vec3::new(4.0, 0.0, 0.0),
        );
        assert!(
            inside.x > 29_999_980.0 && inside.x < 30_000_000.0,
            "the tick moved the player, still inside the edge: {inside:?}"
        );
        let crossed = tick_from(
            game,
            Vec3::new(29_999_980.0, 64.0, 8.0),
            Vec3::new(40.0, 0.0, 0.0),
        );
        assert_eq!(
            crossed.x, 29_999_999.0,
            "Player.tick's positive X edge, after the move"
        );
        let crossed_z = tick_from(
            game,
            Vec3::new(8.0, 64.0, -29_999_980.0),
            Vec3::new(0.0, 0.0, -40.0),
        );
        assert_eq!(
            crossed_z.z, -29_999_999.0,
            "Player.tick's negative Z edge, after the move"
        );
        // Y has no clamp: the world is not bounded above.
        let up = tick_from(game, Vec3::new(8.0, 30_000_000.0, 8.0), Vec3::ZERO);
        assert_eq!(up.y, 30_000_000.0, "Y is left alone");
        // A player inside the world keeps the position its move gave it.
        let plain = tick_from(game, Vec3::new(8.0, 64.0, 8.0), Vec3::ZERO);
        assert_eq!(
            plain,
            Vec3::new(8.0, 64.0, 8.0),
            "a position inside the world"
        );
        server.shutdown();
    });
}

#[test]
#[ignore = "daily"]
fn a_mounted_tick_keeps_the_seat_past_the_world_edge() {
    with_client_game(|game| {
        let server = connect(game);
        // A seat half a block past the edge. `Entity.rideTick` runs Player.tick,
        // clamp and all, and then seats the rider on the vehicle
        // (`Entity.java:2433-2439`), so the seat's position is what the tick
        // ends with; a clamp applied after the seating would pull the rider off
        // it every tick.
        let mut player = PlayerMotion::new(game.motion, Vec3::new(8.0, 64.0, 8.0)).unwrap();
        player.ground.on_ground = true;
        game.player = Some(player);
        light_column(game, Vec3::new(8.0, 64.0, 8.0));
        let seat = Vec3::new(29_999_999.5, 64.0, 8.0);
        game.spawn_entity(
            90,
            90,
            "minecraft:area_effect_cloud",
            [seat.x, seat.y, seat.z],
            [0.0; 3],
        );
        let me = game.remote.as_ref().unwrap().entity_id;
        game.handle_packet(C::SetPassengers(play::SetPassengers {
            vehicle: 90,
            passengers: vec![me],
        }))
        .unwrap();
        assert_eq!(game.riding, Some(90), "the local player rides the seat");
        game.tick_remote_player(true, false).unwrap();
        let at = game.player.as_ref().unwrap().position;
        assert!(
            (at.x - seat.x).abs() < 1e-6,
            "the rider keeps the seat's x, {at:?} against {seat:?}"
        );
        assert!(
            (at.z - seat.z).abs() < 1e-6,
            "the rider keeps the seat's z, {at:?} against {seat:?}"
        );
        server.shutdown();
    });
}
