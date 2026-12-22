//! Keep both storage owners alive across a crossing. No writer teardown
//! can hide a stale autosave left behind by an in-flight transfer.
use super::hold_tests::{CONN, server};
use crate::game::{
    Dim, Game, native_player_death::tests::new_guest, world_loading::dimension_facts_test_lock,
};
use horizon_client::{
    chunk::Chunk,
    maxless::{BigInt, SHAPE, Window, storage::Store},
    mobs::Who,
};
use horizon_core::geometry::Vec3;
use horizon_gameplay::fireworks::Rocket;
use std::sync::Arc;

pub(super) fn open_maxless(game: &mut Game<'_>, root: &std::path::Path) {
    game.world_root = root.to_path_buf();
    game.level_shapes.overworld = SHAPE;
    let window = Window::new(Default::default()).unwrap();
    Store::create(root, game.level.seed, &window).unwrap();
    game.level.maxless = Some(window);
    reopen(game);
    load_column(game);
}

fn reopen(game: &mut Game<'_>) {
    let mut fresh = game.open_level(game.dim).unwrap();
    game.swap_level(&mut fresh);
    drop(fresh);
    game.reset_entity_residency();
}

fn load_column(game: &mut Game<'_>) {
    let chunk = Chunk::with_layout(0, 0, SHAPE.column());
    game.world.chunks.insert((0, 0), Arc::new(chunk));
}

#[test]
#[ignore = "daily"]
fn maxless_elytra_boost_moves_once_between_retained_writers() {
    crate::game::region_teleport_tests::on_server_stack(|| {
        let mut resources = None;
        let dir = tempfile::tempdir().unwrap();
        let (mut game, _rx) = server(&mut resources);
        let _guard = dimension_facts_test_lock();
        open_maxless(&mut game, dir.path());
        game.next_entity = 100;

        // Two players, one in each of two adjacent, nonoverlapping windows.
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.update_guest(CONN, |g| g.position[1] = 128.25).unwrap();
        let mut other = new_guest(8, 88);
        other.dimension = Dim::Overworld.id().into();
        other.loaded = true;
        other.load_timeout = 0;
        other.health = 20.0;
        other.position = [0.5, 768.25, 0.5];
        hub.guests.push(other);
        game.tick_maxless().unwrap();
        let upper = Dim::from_name(game.lan.as_ref().unwrap().hub.guest(8).unwrap().dimension);
        assert_ne!(upper, Dim::Overworld);
        assert_eq!(game.maxless_frame(upper).unwrap().origin, BigInt::from(640));
        game.enter_level(upper).unwrap();
        load_column(&mut game);
        let high = game.save.clone();
        let free = game.take_entity_id();
        game.rockets
            .push(Rocket::remote(free, Vec3::new(0.5, 88.0, 0.5), Vec3::ZERO));
        let free_uuid = game.uuid_for(free);
        game.save_entities(true).unwrap();

        game.enter_level(Dim::Overworld).unwrap();
        let low = game.save.clone();
        let root = game.take_entity_id();
        let rider = game.take_entity_id();
        let at = Vec3::new(0.5, 128.25, 0.5);
        let motion = Vec3::new(0.0, 1.5, 0.0);
        let mut shot = Rocket::remote(root, at, motion);
        shot.set_owner(Some(Who::Player), None, Some(CONN));
        shot.attached = true;
        shot.life = 5;
        shot.lifetime = 47;
        game.rockets.push(shot);
        game.rockets.push(Rocket::remote(
            rider,
            Vec3::new(0.5, 128.75, 0.5),
            Vec3::ZERO,
        ));
        let uuid = game.uuid_for(root);
        let child_uuid = game.uuid_for(rider);
        game.link_loaded_passenger(rider, root);
        assert_eq!(game.passenger_tree(root), [root, rider]);
        game.save_entities(true).unwrap();
        assert_eq!(low.try_load_entities(0, 0).unwrap().len(), 1);

        // Compress the opposing flights into one placement tick so both
        // existing writers are retained. Their occupants trade places.
        game.server_trips.clear();
        for rocket in &mut game.rockets {
            rocket.position.y += 640.0;
        }
        let hub = &mut game.lan.as_mut().unwrap().hub;
        hub.update_guest(CONN, |g| g.position[1] += 640.0).unwrap();
        hub.update_guest(8, |g| g.position[1] -= 640.0).unwrap();
        game.tick_maxless().unwrap();
        assert!(Arc::ptr_eq(&game.save, &low));
        assert!(game.rockets.is_empty());
        assert!(low.try_load_entities(0, 0).unwrap().is_empty());
        game.enter_level(upper).unwrap();
        assert!(Arc::ptr_eq(&game.save, &high));
        assert_eq!(game.rockets.len(), 3);
        let arrived = game.rockets.iter().find(|r| r.attached).unwrap();
        assert_eq!(arrived.guest, Some(CONN));
        assert_eq!(arrived.owner, Some(Who::Player));
        assert_eq!((arrived.life, arrived.lifetime), (5, 47));
        assert_eq!(arrived.position, at);
        assert_eq!(arrived.velocity, motion);
        let id = arrived.id;
        assert_ne!(id, root);
        assert_eq!(game.uuid_for(id), uuid);
        let tree = game.passenger_tree(id);
        assert_eq!(tree.len(), 2);
        assert_eq!(game.uuid_for(tree[1]), child_uuid);
        game.save_entities(true).unwrap();
        high.flush_durable().unwrap();
        drop((low, high));

        // Reopen the actual stores. Only the destination contains the
        // flight and its passenger, alongside its pre-existing free rocket.
        reopen(&mut game);
        load_column(&mut game);
        let tags = game.save.try_load_entities(0, 0).unwrap();
        assert_eq!(tags.len(), 2);
        game.world.queue_entity_nbt((0, 0), tags);
        game.spawn_loaded_entities();
        assert_eq!(game.rockets.len(), 3);
        assert!(game.vehicle_by_uuid(free_uuid).is_some());
        let id = game.vehicle_by_uuid(uuid).unwrap();
        let rider = game.vehicle_by_uuid(child_uuid).unwrap();
        assert_eq!(game.passenger_tree(id), [id, rider]);
        let saved = game.rockets.iter().find(|r| r.id == id).unwrap();
        assert_eq!((saved.life, saved.lifetime), (5, 47));
        assert_eq!(saved.velocity, motion);
        assert!(!saved.attached && saved.guest.is_none());
        game.enter_level(Dim::Overworld).unwrap();
        reopen(&mut game);
        assert!(game.save.try_load_entities(0, 0).unwrap().is_empty());
        drop(game);
    });
}
