//! `player_move`: a changed report is held for the mods, ruled on, and the inbox waits behind it.
use super::*;
pub(super) use crate::lan::guest::InboxItem;

pub(super) fn with_input_context<T>(run: impl FnOnce(&mut TickCtx<'_>) -> T) -> T {
    let mut world = World::new(horizon_world::registry::BlockStateId(0), 0);
    let mut next_entity = 2;
    let border = crate::worldborder::WorldBorder::default();
    run(&mut TickCtx {
        sea_level: 63,
        world: &mut world,
        entities: &[],
        next_entity: &mut next_entity,
        spawn: [0.5, 64.0, 0.5],
        spawn_angle: [0.0; 2],
        spawn_dimension: "minecraft:overworld",
        difficulty: 2,
        difficulty_locked: false,
        clock_rate: 1.0,
        tick_rate: 20.0,
        tick_frozen: false,
        tick_steps: Default::default(),
        collision: None,
        border: &border,
        streaming: None,
    })
}

pub(super) fn at(x: f64) -> S {
    S::MovePlayerPos(play::MovePlayerPos {
        x,
        y: 64.0,
        z: 0.0,
        flags: 1,
    })
}

/// A report that moves and claims no ground.
pub(super) fn walking(x: f64) -> S {
    S::MovePlayerPos(play::MovePlayerPos {
        x,
        y: 64.0,
        z: 0.0,
        flags: 0,
    })
}

pub(super) fn turned(yaw: f32) -> S {
    S::MovePlayerRot(play::MovePlayerRot {
        yaw,
        pitch: 0.0,
        flags: 1,
    })
}

/// A hub at tick 10 whose guest 0 stands at `(0, 64, 0)`, entered its level at tick 0 and listens (or not).
pub(super) fn standing(listened: bool, inbox: Vec<S>) -> Hub {
    let (mut hub, _rx) = hub_with_a_guest();
    hub.moves_listened = listened;
    // Long after the guest entered its level (tick 0): its first tick there is long past.
    hub.ticks = 10;
    hub.guests.update(0, |g| {
        g.load_timeout = 0;
        g.position = [0.0, 64.0, 0.0];
        g.first_good = g.position;
        g.yaw = 0.0;
        g.pitch = 0.0;
        g.last_reported = (g.position, [0.0, 0.0]);
        g.ticks = 1;
        g.inbox.extend(inbox.into_iter().map(InboxItem::uncredited));
    });
    hub
}

pub(super) fn drain(hub: &mut Hub) -> Vec<HostEvent> {
    with_input_context(|ctx| hub.drain_packets(ctx))
}

pub(super) fn moves(events: &[HostEvent]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|e| match e {
            HostEvent::PlayerMove(conn) => Some(*conn),
            _ => None,
        })
        .collect()
}

pub(super) fn tick_end() -> S {
    S::ClientTickEnd(horizon_protocol::packets::Empty)
}

/// The guest's accepted look as `[yaw, pitch]`.
fn look(hub: &Hub) -> [f32; 2] {
    [hub.guests[0].yaw, hub.guests[0].pitch]
}

#[test]
fn a_missing_displacement_echo_resynchronizes_instead_of_reapplying_the_move() {
    let mut hub = standing(false, vec![at(1.0)]);
    hub.guests.update(0, |g| {
        g.record_player_displacement(1, 10, g.position, [1.0, 64.0, 0.0], true);
    });
    hub.ticks = 31;
    drain(&mut hub);
    assert_eq!(hub.guests[0].position, [1.0, 64.0, 0.0]);
    assert!(hub.guests[0].awaiting_teleport.is_some());
}

#[test]
fn recheck_displaced_report_refusal_keeps_last_reported_at_guest_position() {
    use super::ground_claim_tests::air_only;
    use horizon_core::geometry::{Aabb, Vec3};
    use horizon_world::{
        block_collision::BlockCollisionRegistry, collision::CachedCollisionRegistry,
        registry::BlockStateId,
    };
    use std::sync::Arc;

    let (registry, table) = air_only();
    let cached = CachedCollisionRegistry::from_nbt(&table, &registry).unwrap();
    let collision = BlockCollisionRegistry::new(Arc::new(cached)).unwrap();
    let world = World::new(BlockStateId(0), 0);
    let border = crate::worldborder::WorldBorder::default();

    let mut hub = standing(true, vec![at(0.5)]);
    let conn = hub.guests[0].conn;
    assert_eq!(moves(&drain(&mut hub)), [conn]);

    hub.guests.update(0, |g| {
        g.record_player_displacement(1, 10, g.position, [2.0, 64.0, 0.0], true);
    });
    // Place a solid obstacle across the translated walk remainder [2.0 -> 2.5].
    hub.entity_colliders.push(Aabb::new(
        Vec3::new(2.3, 64.0, -1.0),
        Vec3::new(3.3, 66.0, 1.0),
    ));
    hub.recheck_displaced_report(conn, &world, &collision, border.geometry());

    let pending = hub.guests[0].pending_move.as_ref().unwrap();
    assert_eq!(pending.report.to, [2.0, 64.0, 0.0]);
    assert_eq!(hub.guests[0].last_reported.0, [2.0, 64.0, 0.0]);

    hub.resolve_move(conn, true);
    assert_eq!(hub.guests[0].position, [2.0, 64.0, 0.0]);
    assert_eq!(hub.guests[0].last_reported.0, [2.0, 64.0, 0.0]);

    // After acknowledging the displacement, a stationary report at the true position
    // must not be held as a change against a stale baseline.
    let ack = 1u64.to_be_bytes();
    hub.guests.update(0, |g| {
        g.acknowledge_player_displacement(&ack);
        g.inbox.push_back(InboxItem::uncredited(at(2.0)));
    });
    assert!(moves(&drain(&mut hub)).is_empty());
}

#[test]
fn recheck_displaced_report_refusal_restores_horizontal_collision_flag() {
    use super::ground_claim_tests::air_only;
    use horizon_core::geometry::{Aabb, Vec3};
    use horizon_world::{
        block_collision::BlockCollisionRegistry, collision::CachedCollisionRegistry,
        registry::BlockStateId,
    };
    use std::sync::Arc;

    let (registry, table) = air_only();
    let cached = CachedCollisionRegistry::from_nbt(&table, &registry).unwrap();
    let collision = BlockCollisionRegistry::new(Arc::new(cached)).unwrap();
    let world = World::new(BlockStateId(0), 0);
    let border = crate::worldborder::WorldBorder::default();

    for (initial_ground, initial_horizontal, packet_flags) in
        [(true, true, 0u8), (false, false, 3u8)]
    {
        let packet = S::MovePlayerPos(play::MovePlayerPos {
            x: 0.5,
            y: 64.0,
            z: 0.0,
            flags: packet_flags,
        });
        let mut hub = standing(true, vec![packet]);
        hub.guests.update(0, |g| {
            g.on_ground = initial_ground;
            g.rests_on_ground = initial_ground;
            g.horizontal_collision = initial_horizontal;
        });
        let conn = hub.guests[0].conn;
        assert_eq!(moves(&drain(&mut hub)), [conn]);

        hub.guests.update(0, |g| {
            g.record_player_displacement(1, 10, g.position, [2.0, 64.0, 0.0], initial_ground);
        });
        hub.entity_colliders.push(Aabb::new(
            Vec3::new(2.3, 64.0, -1.0),
            Vec3::new(3.3, 66.0, 1.0),
        ));
        hub.recheck_displaced_report(conn, &world, &collision, border.geometry());
        hub.resolve_move(conn, true);

        let g = &hub.guests[0];
        assert_eq!(g.on_ground, initial_ground);
        assert_eq!(g.horizontal_collision, initial_horizontal);
    }
}

#[test]
fn loading_blocks_movement_and_attacks_until_the_load_timeout_expires() {
    for (timeout, accepted) in [(2, false), (0, true)] {
        let mut hub = standing(false, vec![S::Attack(play::Attack { id: 7 }), walking(1.0)]);
        hub.guests.update(0, |g| {
            g.loaded = false;
            g.load_timeout = timeout;
        });
        let mut events = drain(&mut hub);
        // Delivering an attack yields before the following movement packet.
        events.extend(drain(&mut hub));
        assert_eq!(
            events.iter().any(|event| matches!(event,
            HostEvent::Packet(_, packet) if matches!(&**packet, S::Attack(_)))),
            accepted
        );
        assert_eq!(
            hub.guests[0].position,
            [if accepted { 1.0 } else { 0.0 }, 64.0, 0.0]
        );
        assert!(!hub.guests[0].loaded);
    }
}

#[test]
fn landing_blocks_actions_as_well_as_movement_until_cleared() {
    let dig = S::PlayerAction(play::PlayerAction {
        action: 0,
        pos: [1, 64, 0],
        direction: 1,
        sequence: 1,
    });
    for (landing, accepted) in [(true, false), (false, true)] {
        let mut hub = standing(false, vec![dig.clone(), walking(1.0)]);
        hub.guests.update(0, |g| {
            g.loaded = true;
            g.load_timeout = 0;
            g.landing = landing;
        });
        let mut events = drain(&mut hub);
        events.extend(drain(&mut hub));
        assert_eq!(
            events.iter().any(|event| matches!(event,
                HostEvent::Packet(_, packet) if matches!(&**packet, S::PlayerAction(_)))),
            accepted
        );
        assert_eq!(
            hub.guests[0].position,
            [if accepted { 1.0 } else { 0.0 }, 64.0, 0.0]
        );
    }
}

#[test]
fn maxless_shift_drops_stale_digs_only_until_its_ack() {
    let dig = |sequence| {
        S::PlayerAction(play::PlayerAction {
            action: 0,
            pos: [1, 64, 0],
            direction: 1,
            sequence,
        })
    };
    let mut hub = standing(false, vec![dig(1)]);
    hub.guests.update(0, |g| g.loaded = true);
    // The new window happens to put the player at the same local position.
    hub.maxless_shift(
        0,
        [0.0, 64.0, 0.0],
        &crate::maxless::BigInt::from(1u64 << 32),
        None,
    );
    assert!(!drain(&mut hub).iter().any(|event| matches!(event,
        HostEvent::Packet(_, p) if matches!(&**p, S::PlayerAction(_)))));
    assert_eq!(hub.guests[0].ack_up_to.get(), 1);
    hub.guests.update(0, |g| {
        g.inbox
            .push_back(InboxItem::uncredited(S::AcceptTeleportation(
                play::AcceptTeleportation {
                    id: g.teleport_counter,
                    x: 0.0,
                    y: 64.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                },
            )));
        g.inbox.push_back(InboxItem::uncredited(dig(2)));
    });
    let mut events = drain(&mut hub);
    events.extend(drain(&mut hub));
    assert!(events.iter().any(|event| matches!(event,
        HostEvent::Packet(_, p) if matches!(&**p, S::PlayerAction(d) if d.sequence == 2))));
}

fn maxless_item_shift(keep: bool) -> Hub {
    let mut hub = standing(false, Vec::new());
    let origin = crate::maxless::BigInt::from(128);
    hub.guests.update(0, |g| {
        g.loaded = true;
        g.maxless_origin = Some(origin.clone());
        g.position = [0.0, 224.0, 0.0];
        g.heard_use = Some(false);
        g.riptide_charge = Some(crate::lan::prediction::launch::Charge {
            since: 0,
            level: 1,
            off_hand: false,
            wet: true,
        });
    });
    let y = if keep { 96.0 } else { 224.0 };
    hub.maxless_shift(0, [0.0, y, 0.0], &origin, keep.then_some(-128));
    hub
}

fn accept_current(hub: &Hub) -> S {
    let (id, [x, y, z]) = hub.guests[0].awaiting_teleport.unwrap();
    S::AcceptTeleportation(play::AcceptTeleportation {
        id,
        x,
        y,
        z,
        yaw: 0.0,
        pitch: 0.0,
    })
}

fn release_item() -> S {
    S::PlayerAction(play::PlayerAction {
        action: 6,
        pos: [0; 3],
        direction: 0,
        sequence: 0,
    })
}

#[test]
fn maxless_rebase_forwards_only_the_item_release_during_ack_and_lighting_holds() {
    for (landing, accepted) in [(false, false), (true, false), (true, true)] {
        let mut hub = maxless_item_shift(true);
        let accept = accept_current(&hub);
        hub.guests.update(0, |g| {
            g.landing = landing;
            g.tp_held = landing;
            if accepted {
                g.inbox.push_back(InboxItem::uncredited(accept));
            }
            for action in [0, 4, 7, 8] {
                g.inbox
                    .push_back(InboxItem::uncredited(S::PlayerAction(play::PlayerAction {
                        action,
                        pos: [0, 96, 0],
                        direction: 1,
                        sequence: 9,
                    })));
            }
            g.inbox.push_back(InboxItem::uncredited(release_item()));
        });
        let events = drain(&mut hub);
        let actions: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HostEvent::Packet(_, packet) => Some(&**packet),
                _ => None,
            })
            .collect();
        assert!(matches!(actions.as_slice(), [S::PlayerAction(a)] if a.action == 6));
        let g = &hub.guests[0];
        assert_eq!(g.ack_up_to.get(), 9);
        assert_eq!(g.heard_use, None);
        assert!(
            g.riptide_charge.is_some(),
            "the game still decides the launch"
        );
        assert!(!g.maxless_cancel_release());
        assert_eq!(g.awaiting_teleport.is_none(), accepted);
    }
}

#[test]
fn maxless_jump_stops_an_in_flight_release_before_the_ack_can_overtake_it() {
    for superseded in [false, true] {
        let mut hub = maxless_item_shift(false);
        if superseded {
            hub.teleport_keeping_motion(0, [12.0, 72.0, 13.0]);
        }
        let accept = accept_current(&hub);
        hub.guests.update(0, |g| {
            g.inbox
                .extend([release_item(), accept].map(InboxItem::uncredited));
        });
        assert!(drain(&mut hub).iter().any(|event| matches!(event,
            HostEvent::Packet(_, p) if matches!(&**p, S::PlayerAction(a) if a.action == 6))));
        let g = &hub.guests[0];
        assert!(g.maxless_cancel_release());
        assert_eq!(g.heard_use, None);
        assert!(g.riptide_charge.is_none());
        drain(&mut hub);
        assert!(hub.guests[0].awaiting_teleport.is_none());
        assert!(!hub.guests[0].maxless_cancel_release());
    }
}

#[test]
fn maxless_release_exception_does_not_follow_the_player_to_another_landing() {
    let mut hub = maxless_item_shift(true);
    let accept = accept_current(&hub);
    hub.guests
        .update(0, |g| g.inbox.push_back(InboxItem::uncredited(accept)));
    drain(&mut hub);
    hub.teleport(0, Some([12.0, 72.0, 13.0]));
    hub.guests.update(0, |g| {
        g.landing = true;
        g.tp_held = true;
        g.inbox.push_back(InboxItem::uncredited(release_item()));
    });
    assert!(!drain(&mut hub).iter().any(|event| matches!(event,
        HostEvent::Packet(_, p) if matches!(&**p, S::PlayerAction(_)))));
    assert_eq!(hub.guests[0].heard_use, Some(false));
}

#[test]
fn maxless_denied_uses_reconcile_owner_predictions_before_ack_and_restore_equipment() {
    use crate::lan::hub::maxless::tests::peer;
    use horizon_protocol::packets::custom_payload::{
        MAXLESS_ORIGIN_CHANNEL, MAXLESS_REJECT_USE_CHANNEL, maxless_rejected_use_sequence,
    };

    for (confirmed, supports_rejection) in [(false, true), (true, true), (false, false)] {
        let mut sync = SyncData::empty();
        sync.builtin.registries.insert(
            "minecraft:item".into(),
            horizon_protocol::registry::Ids::from_names(vec![
                "minecraft:air".into(),
                "minecraft:diamond_helmet".into(),
                "minecraft:iron_helmet".into(),
            ]),
        );
        let (mut hub, _old) = hub_with_sync(sync);
        let _second = add_broadcast_test_guest(&mut hub, 2);
        let channels = [MAXLESS_ORIGIN_CHANNEL, MAXLESS_REJECT_USE_CHANNEL];
        let observer = peer(&mut hub, 1, &channels);
        let owner = peer(
            &mut hub,
            0,
            if supports_rejection {
                &channels
            } else {
                &channels[..1]
            },
        );
        let origin = crate::maxless::BigInt::from(128);
        hub.guests.update(0, |g| {
            g.loaded = true;
            g.load_timeout = 0;
            g.maxless_origin = Some(origin.clone());
            g.selected = 3;
            g.inventory[3] = Some(ItemStack::new("minecraft:diamond_helmet", 1));
            g.armor[0] = Some(ItemStack::new("minecraft:iron_helmet", 1));
            g.told_selected();
            g.equipment_told();
            g.heard_use = Some(true);
        });
        hub.maxless_shift(0, [0.5, 96.0, 0.5], &origin, Some(-128));
        let accept = accept_current(&hub);
        hub.guests.update(0, |g| {
            if confirmed {
                g.landing = true;
                g.tp_held = true;
                g.inbox.push_back(InboxItem::uncredited(accept));
            }
            g.inbox.extend(
                [
                    S::UseItemOn(play::UseItemOn {
                        hand: 0,
                        pos: [1, 96, 0],
                        face: 1,
                        cursor: [0.5, 1.0, 0.5],
                        inside: false,
                        world_border: false,
                        sequence: 8,
                    }),
                    S::UseItem(play::UseItem {
                        hand: 0,
                        yaw: 0.0,
                        pitch: 0.0,
                        sequence: 9,
                    }),
                ]
                .map(InboxItem::uncredited),
            );
        });
        assert!(!drain(&mut hub).iter().any(|event| matches!(event,
            HostEvent::Packet(_, p) if matches!(&**p, S::UseItem(_) | S::UseItemOn(_)))));
        assert_eq!(hub.guests[0].heard_use, Some(true), "earlier use retained");
        with_input_context(|ctx| hub.send_acknowledgements(ctx.world));
        hub.sync_player_state(0);
        let packets = sent(&owner);
        let denied = |p: &C| match p {
            C::CustomPayload(p) if p.channel == MAXLESS_REJECT_USE_CHANNEL => {
                maxless_rejected_use_sequence(&p.data)
            }
            _ => None,
        };
        let ack = packets
            .iter()
            .position(|p| matches!(p, C::BlockChangedAck(a) if a.sequence == 9))
            .unwrap();
        let replies: Vec<_> = packets[..ack].iter().filter_map(denied).collect();
        assert_eq!(
            replies,
            if supports_rejection {
                vec![8, 9]
            } else {
                vec![]
            }
        );
        assert!(sent(&observer).iter().all(|p| denied(p).is_none()));
        let updates: Vec<_> = packets
            .iter()
            .filter_map(|p| match p {
                C::ContainerSetContent(c) if c.container == 0 => {
                    Some([39, 5].map(|slot| c.items[slot].as_ref().map(|s| s.item)))
                }
                _ => None,
            })
            .collect();
        assert_eq!(updates, [[Some(1), Some(2)]]);
    }
}

#[test]
fn maxless_refused_drops_correct_the_authoritative_hotbar_once_per_tick() {
    let mut sync = SyncData::empty();
    sync.builtin.registries.insert(
        "minecraft:item".into(),
        horizon_protocol::registry::Ids::from_names(vec![
            "minecraft:air".into(),
            "minecraft:stone".into(),
        ]),
    );
    let (mut hub, rx) = hub_with_sync(sync);
    let origin = crate::maxless::BigInt::from(128);
    hub.guests.update(0, |g| {
        g.loaded = true;
        g.load_timeout = 0;
        g.maxless_origin = Some(origin.clone());
        g.selected = 3;
        g.inventory[3] = Some(ItemStack::new("minecraft:stone", 17));
        g.told_selected();
    });
    hub.maxless_shift(0, [0.5, 96.0, 0.5], &origin, Some(-128));
    for (action, count) in [(5, 17), (4, 23)] {
        hub.guests.update(0, |g| {
            for _ in 0..2 {
                g.inbox
                    .push_back(InboxItem::uncredited(S::PlayerAction(play::PlayerAction {
                        action,
                        pos: [0; 3],
                        direction: 0,
                        sequence: 0,
                    })));
            }
        });
        assert!(!drain(&mut hub).iter().any(|event| matches!(event,
            HostEvent::Packet(_, p) if matches!(&**p, S::PlayerAction(_)))));
        assert_eq!(hub.guests[0].inventory[3].as_ref().unwrap().count, 17);
        // First the unchanged stack, then a pickup before the same tick's sync.
        hub.guests
            .update(0, |g| g.inventory[3].as_mut().unwrap().count = count);
        hub.sync_player_state(0);
        hub.sync_player_state(0);
        let replies: Vec<_> = sent(&rx)
            .into_iter()
            .filter_map(|p| match p {
                C::ContainerSetContent(c) if c.container == 0 => {
                    c.items[39].as_ref().map(|stack| (stack.item, stack.count))
                }
                _ => None,
            })
            .collect();
        assert_eq!(replies, [(1, count as i32)]);
    }
}

#[test]
fn landing_preserves_sprint_reports_but_blocks_other_player_commands() {
    let cmd = |action| {
        S::PlayerCommand(play::PlayerCommand {
            id: 1,
            action,
            data: 0,
        })
    };
    let mut hub = standing(false, vec![cmd(2), cmd(0), cmd(3), cmd(4), cmd(5), cmd(6)]);
    hub.guests.update(0, |g| {
        g.loaded = true;
        g.load_timeout = 0;
        g.landing = true;
        g.sprinting = true;
        g.client_sprinting = true;
    });
    let events = drain(&mut hub);
    assert!(!hub.guests[0].sprinting);
    assert!(!hub.guests[0].client_sprinting);
    let actions: Vec<i32> = events
        .iter()
        .filter_map(|event| match event {
            HostEvent::Packet(_, packet) => match &**packet {
                S::PlayerCommand(p) => Some(p.action),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(actions, vec![2]);

    hub.guests
        .update(0, |g| g.inbox.push_back(InboxItem::uncredited(cmd(1))));
    let events = drain(&mut hub);
    assert!(hub.guests[0].sprinting);
    assert!(hub.guests[0].client_sprinting);
    assert!(events.iter().any(|event| matches!(
        event,
        HostEvent::Packet(_, packet) if matches!(&**packet, S::PlayerCommand(p) if p.action == 1)
    )));
}

#[test]
fn landing_acknowledges_discarded_predicted_interactions_without_running_them() {
    let cases = [
        (
            S::PlayerAction(play::PlayerAction {
                action: 0,
                pos: [1, 64, 0],
                direction: 1,
                sequence: 4,
            }),
            4,
        ),
        (
            S::UseItemOn(play::UseItemOn {
                hand: 0,
                pos: [1, 64, 0],
                face: 1,
                cursor: [0.5, 1.0, 0.5],
                inside: false,
                world_border: false,
                sequence: 7,
            }),
            7,
        ),
        (
            S::UseItem(play::UseItem {
                hand: 0,
                sequence: 9,
                yaw: 0.0,
                pitch: 0.0,
            }),
            9,
        ),
        (
            S::PlayerAction(play::PlayerAction {
                action: 4,
                pos: [0; 3],
                direction: 0,
                sequence: 0,
            }),
            -1,
        ),
    ];
    for (packet, expected_ack) in cases {
        let mut hub = standing(false, vec![packet]);
        hub.guests.update(0, |g| {
            g.loaded = true;
            g.load_timeout = 0;
            g.landing = true;
        });
        let events = drain(&mut hub);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HostEvent::Packet(_, _))),
            "landing hold must keep discarded interaction effects blocked"
        );
        assert_eq!(hub.guests[0].ack_up_to.get(), expected_ack);
    }
}

#[test]
fn respawn_clears_stale_landing_and_tp_held() {
    let mut hub = standing(false, vec![]);
    hub.guests.update(0, |g| {
        g.landing = true;
        g.tp_held = true;
    });
    with_input_context(|ctx| {
        hub.respawn_with(0, [0.5, 64.0, 0.5], None, ctx, false);
    });
    assert!(!hub.guests[0].landing);
    assert!(!hub.guests[0].tp_held);
}

#[test]
fn respawn_clears_stale_collision_flags() {
    let mut hub = standing(false, vec![]);
    hub.guests.update(0, |g| {
        g.horizontal_collision = true;
        g.vertical_collision = true;
        g.vertical_collision_below = true;
    });
    with_input_context(|ctx| {
        hub.respawn_with(0, [0.5, 64.0, 0.5], None, ctx, false);
    });
    assert!(!hub.guests[0].horizontal_collision);
    assert!(!hub.guests[0].vertical_collision);
    assert!(!hub.guests[0].vertical_collision_below);

    // Credits return skips `prepare_respawn` inside `respawn_with`, so it must clear them too.
    hub.guests.update(0, |g| {
        g.horizontal_collision = true;
        g.vertical_collision = true;
        g.vertical_collision_below = true;
    });
    hub.begin_credits_respawn(0, [0.5, 64.0, 0.5]);
    assert!(!hub.guests[0].horizontal_collision);
    assert!(!hub.guests[0].vertical_collision);
    assert!(!hub.guests[0].vertical_collision_below);

    hub.guests.update(0, |g| {
        g.horizontal_collision = true;
        g.vertical_collision = true;
        g.vertical_collision_below = true;
    });
    with_input_context(|ctx| {
        hub.respawn_with(0, [0.5, 64.0, 0.5], None, ctx, false);
    });
    assert!(!hub.guests[0].horizontal_collision);
    assert!(!hub.guests[0].vertical_collision);
    assert!(!hub.guests[0].vertical_collision_below);
}

#[test]
fn two_reports_in_one_tick_are_heard_in_order_each_from_the_one_before_when_both_pass() {
    let mut hub = standing(true, vec![turned(10.0), turned(20.0)]);
    let conn = hub.guests[0].conn;
    assert_eq!(moves(&drain(&mut hub)), [conn], "the first is held");
    assert_eq!(hub.guests[0].inbox.len(), 1, "the second keeps its place");
    assert_eq!(
        look(&hub),
        [0.0, 0.0],
        "nothing is applied before the ruling"
    );
    let first = hub.pending_move_report(conn).unwrap();
    assert_eq!(
        (first.from_rotation, first.to_rotation),
        ([0.0, 0.0], [10.0, 0.0])
    );
    hub.resolve_move(conn, true);
    assert_eq!(look(&hub), [10.0, 0.0]);
    assert_eq!(moves(&drain(&mut hub)), [conn]);
    let second = hub.pending_move_report(conn).unwrap();
    assert_eq!(
        (second.from_rotation, second.to_rotation),
        ([10.0, 0.0], [20.0, 0.0])
    );
    hub.resolve_move(conn, true);
    assert_eq!(look(&hub), [20.0, 0.0]);
    assert!(hub.guests[0].inbox.is_empty());
}

#[test]
fn a_veto_of_the_first_of_two_reports_in_one_tick_corrects_and_the_second_is_not_heard() {
    let mut hub = standing(true, vec![turned(10.0), turned(20.0)]);
    let conn = hub.guests[0].conn;
    assert_eq!(moves(&drain(&mut hub)), [conn]);
    hub.resolve_move(conn, false);
    assert_eq!(look(&hub), [0.0, 0.0], "the vetoed report is not applied");
    assert!(hub.guests[0].awaiting_teleport.is_some());
    // The second waited behind it, and meets the unconfirmed correction: no hearing. Vanilla's
    // `handleMovePlayer` still snaps the turn while `updateAwaitingTeleport` holds
    // (`absSnapRotationTo`), so the look follows the second report and the position stays.
    assert!(moves(&drain(&mut hub)).is_empty());
    assert!(hub.guests[0].pending_move.is_none());
    assert!(hub.guests[0].inbox.is_empty());
    assert!(hub.guests[0].awaiting_teleport.is_some());
    assert_eq!(look(&hub), [20.0, 0.0]);
}

#[test]
fn two_reports_in_one_tick_with_no_listener_are_committed_at_once_in_order() {
    let mut hub = standing(false, vec![turned(10.0), turned(20.0)]);
    assert!(moves(&drain(&mut hub)).is_empty());
    assert_eq!(look(&hub), [20.0, 0.0]);
    assert!(hub.guests[0].pending_move.is_none());
    assert!(hub.guests[0].inbox.is_empty());
}

#[test]
fn the_end_of_the_client_tick_and_the_next_report_keep_their_order_behind_a_held_report() {
    let mut hub = standing(true, vec![at(0.5), tick_end(), at(0.75)]);
    let conn = hub.guests[0].conn;
    assert_eq!(moves(&drain(&mut hub)), [conn]);
    assert_eq!(hub.guests[0].inbox.len(), 2, "tick end and report wait");
    assert!(
        hub.guests[0].position_this_tick,
        "the tick end has not been read"
    );
    hub.resolve_move(conn, true);
    assert_eq!(moves(&drain(&mut hub)), [conn]);
    let g = &hub.guests[0];
    assert!(
        !g.disconnect_pending,
        "the tick end was read before the report, so it is not a second position in one client tick"
    );
    assert_eq!(g.position, [0.5, 64.0, 0.0]);
    let second = hub.pending_move_report(conn).unwrap();
    assert_eq!(
        (second.from, second.to),
        ([0.5, 64.0, 0.0], [0.75, 64.0, 0.0])
    );
}

#[test]
fn a_veto_drops_the_report_and_corrects_the_client() {
    let mut hub = standing(true, vec![at(0.5)]);
    let conn = hub.guests[0].conn;
    drain(&mut hub);
    let counter = hub.guests[0].teleport_counter;
    hub.resolve_move(conn, false);
    let g = &hub.guests[0];
    assert_eq!(g.position, [0.0, 64.0, 0.0], "the report is not applied");
    assert_eq!(
        g.teleport_counter,
        counter + 1,
        "the client got the teleport correction"
    );
    assert_eq!(
        g.awaiting_teleport.map(|(_, at)| at),
        Some([0.0, 64.0, 0.0])
    );
    assert!(g.pending_move.is_none());
    assert!(g.moves.is_empty(), "its bookkeeping was skipped");
}

#[test]
fn a_report_that_changes_nothing_is_not_held() {
    let mut hub = standing(true, vec![at(0.0)]);
    let events = drain(&mut hub);
    assert!(moves(&events).is_empty(), "the same position is not heard");
    assert!(hub.guests[0].pending_move.is_none());
}

#[test]
fn a_turn_alone_is_held() {
    let mut hub = standing(true, vec![turned(30.0)]);
    let conn = hub.guests[0].conn;
    assert_eq!(moves(&drain(&mut hub)), [conn]);
    let report = hub.pending_move_report(conn).unwrap();
    assert_eq!(report.from, report.to, "only the look changed");
    assert_eq!(
        (report.from_rotation, report.to_rotation),
        ([0.0, 0.0], [30.0, 0.0])
    );
}

#[test]
fn with_no_listener_the_report_is_committed_in_place_and_nothing_is_held() {
    let mut hub = standing(false, vec![at(0.5)]);
    let events = drain(&mut hub);
    assert!(moves(&events).is_empty());
    let g = &hub.guests[0];
    assert_eq!(g.position, [0.5, 64.0, 0.0]);
    assert!(g.pending_move.is_none());
    assert!(g.inbox.is_empty());
}

/// What a vetoed report does to the counters: the server's own checks and the anticheat's record
/// of the client's ticks saw it before the hook, and the packets behind it are read after the ruling, in order.
#[test]
fn a_vetoed_report_is_counted_before_the_hook_and_adds_no_violation() {
    let mut hub = standing(true, vec![walking(0.5), tick_end()]);
    let config = horizon_anticheat::Config::default();
    hub.set_anticheat(config.clone());
    let conn = hub.guests[0].conn;
    assert_eq!(moves(&drain(&mut hub)), [conn]);
    let g = &hub.guests[0];
    assert_eq!(g.received_moves, 1, "the speed check's window counted it");
    assert_eq!(
        g.record.as_ref().map(|r| r.ended()),
        Some(0),
        "its tick end waits"
    );
    assert_eq!(
        g.anticheat.timer.ms, 0.0,
        "the timer has not read the tick end"
    );
    hub.resolve_move(conn, false);
    assert!(
        hub.guests[0].moves.is_empty(),
        "its bookkeeping was skipped"
    );
    assert!(moves(&drain(&mut hub)).is_empty());
    let g = &hub.guests[0];
    let record = g.record.as_ref().unwrap();
    assert_eq!(record.ended(), 1, "the tick end was read after the ruling");
    assert_eq!(
        record.ticks().last().and_then(|t| t.position),
        Some([0.5, 64.0, 0.0]),
        "the record holds what the client sent, vetoed or not"
    );
    assert_eq!(g.anticheat.timer.ms, -50.0, "one tick end of the timer");
    for check in horizon_anticheat::Check::ALL {
        assert_eq!(g.anticheat.vl(&config, *check, hub.ticks), 0.0, "{check:?}");
    }
}

/// The `player_move_packet` events of `events`: `(conn, to, to_rotation, flags)`.
#[allow(clippy::type_complexity)]
fn packets(events: &[HostEvent]) -> Vec<(u32, [f64; 3], [f32; 2], (bool, bool, bool))> {
    events
        .iter()
        .filter_map(|e| match e {
            HostEvent::PlayerMovePacket {
                conn,
                to,
                to_rotation,
                on_ground,
                has_position,
                has_rotation,
            } => Some((
                *conn,
                *to,
                *to_rotation,
                (*on_ground, *has_position, *has_rotation),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_packet_that_changes_nothing_is_heard_as_a_packet_and_not_as_a_move() {
    let mut hub = standing(false, vec![at(0.0)]);
    hub.move_packets_listened = true;
    let conn = hub.guests[0].conn;
    let events = drain(&mut hub);
    assert!(moves(&events).is_empty(), "player_move keeps its rule");
    assert_eq!(
        packets(&events),
        [(conn, [0.0, 64.0, 0.0], [0.0, 0.0], (true, true, false))]
    );
}

#[test]
fn a_status_only_packet_is_heard_with_neither_position_nor_rotation() {
    let status = S::MovePlayerStatus(play::MovePlayerStatus { flags: 0 });
    let mut hub = standing(false, vec![status]);
    hub.move_packets_listened = true;
    let conn = hub.guests[0].conn;
    assert_eq!(
        packets(&drain(&mut hub)),
        [(conn, [0.0, 64.0, 0.0], [0.0, 0.0], (false, false, false))]
    );
}

#[test]
fn a_turn_is_heard_as_a_rotation_without_a_position() {
    let mut hub = standing(true, vec![turned(30.0)]);
    hub.move_packets_listened = true;
    let conn = hub.guests[0].conn;
    let events = drain(&mut hub);
    assert_eq!(moves(&events), [conn], "a turn is also a player_move");
    assert_eq!(
        packets(&events),
        [(conn, [0.0, 64.0, 0.0], [30.0, 0.0], (true, false, true))]
    );
}

#[test]
fn a_walking_packet_keeps_the_clients_ground_flag_and_no_listener_hears_nothing() {
    let mut hub = standing(false, vec![walking(1.0)]);
    hub.move_packets_listened = true;
    let events = drain(&mut hub);
    assert!(matches!(
        packets(&events).as_slice(),
        [(_, [x, _, _], _, (false, true, false))] if *x == 1.0
    ));
    let mut hub = standing(false, vec![walking(1.0)]);
    assert!(packets(&drain(&mut hub)).is_empty());
}

#[test]
fn the_first_tick_in_a_level_is_not_heard_as_a_packet() {
    let mut hub = standing(false, vec![at(1.0)]);
    hub.move_packets_listened = true;
    hub.guests.update(0, |g| g.level_entered = 9);
    assert!(packets(&drain(&mut hub)).is_empty());
}

/// A status-only packet whose ground flag follows `n`: it passes the one-position-a-tick guard
/// each time, so a client can send any number of them.
fn status(n: usize) -> S {
    S::MovePlayerStatus(play::MovePlayerStatus {
        flags: u8::from(n.is_multiple_of(3)),
    })
}

#[test]
fn more_packets_than_the_budget_are_told_over_the_next_ticks_in_order() {
    let total = MOVE_PACKET_BUDGET + 3;
    let mut hub = standing(false, (0..total).map(status).collect());
    hub.move_packets_listened = true;
    let first = packets(&drain(&mut hub));
    assert_eq!(
        first.len(),
        MOVE_PACKET_BUDGET,
        "exactly the budget in one tick"
    );
    // The next tick has no new packet: the rest still comes, in order.
    hub.ticks += 1;
    let second = packets(&drain(&mut hub));
    assert_eq!(second.len(), 3);
    let grounds: Vec<bool> = first.iter().chain(&second).map(|p| p.3.0).collect();
    let want: Vec<bool> = (0..total).map(|n| n % 3 == 0).collect();
    assert_eq!(grounds, want);
    hub.ticks += 1;
    assert!(packets(&drain(&mut hub)).is_empty());
}

#[test]
fn the_queue_of_packets_over_the_budget_is_bounded_and_drops_the_oldest() {
    let total = MOVE_PACKET_BUDGET + MOVE_PACKET_QUEUE + 5;
    let mut hub = standing(false, (0..total).map(status).collect());
    hub.move_packets_listened = true;
    assert_eq!(packets(&drain(&mut hub)).len(), MOVE_PACKET_BUDGET);
    assert_eq!(hub.guests[0].move_packet_queue.len(), MOVE_PACKET_QUEUE);
    // The 5 oldest of those over the budget were dropped: the queue starts at packet 13.
    let want = (MOVE_PACKET_BUDGET + 5).is_multiple_of(3);
    assert_eq!(hub.guests[0].move_packet_queue[0].on_ground, want);
}

#[test]
fn waiting_packets_are_dropped_when_the_guest_is_frozen_for_a_transfer() {
    let total = MOVE_PACKET_BUDGET + 3;
    let mut hub = standing(false, (0..total).map(status).collect());
    hub.move_packets_listened = true;
    assert_eq!(packets(&drain(&mut hub)).len(), MOVE_PACKET_BUDGET);
    assert_eq!(hub.guests[0].move_packet_queue.len(), 3);
    hub.guests.update(0, |g| g.held = true);
    hub.ticks += 1;
    assert!(
        packets(&drain(&mut hub)).is_empty(),
        "a frozen guest is not heard"
    );
    assert!(hub.guests[0].move_packet_queue.is_empty());
}

/// `handlePlayerPositionChange` calls `jumpFromGround` on a move up off the
/// ground with no spectator exemption: a spectator's server copy jumps too
/// (its jump statistic and exhaustion are the copy's, as any player's).
#[test]
fn a_spectator_move_up_off_the_ground_jumps() {
    let up = S::MovePlayerPos(play::MovePlayerPos {
        x: 0.0,
        y: 64.5,
        z: 0.0,
        flags: 0,
    });
    let mut hub = standing(false, vec![up]);
    hub.guests.update(0, |g| {
        g.on_ground = true;
        g.change_game_mode(3);
    });
    assert!(hub.guests[0].spectator());
    let events = drain(&mut hub);
    assert!(
        events.iter().any(|e| matches!(e, HostEvent::Jump { .. })),
        "a spectator's move up off the ground jumps"
    );
}

/// The packet's `horizontalCollision` claim (flags bit 1) reaches the server
/// body's `setOnGroundWithMovement`, kept on the committed move.
#[test]
fn the_packet_horizontal_collision_claim_is_kept_on_the_move() {
    for (flags, want) in [(3, true), (1, false)] {
        let packet = S::MovePlayerPos(play::MovePlayerPos {
            x: 1.0,
            y: 64.0,
            z: 0.0,
            flags,
        });
        let mut hub = standing(false, vec![packet]);
        let _ = drain(&mut hub);
        let moves = &hub.guests[0].moves;
        assert_eq!(moves.len(), 1, "flags {flags}");
        assert_eq!(moves[0].horizontal_collision, want, "flags {flags}");
        assert_eq!(moves[0].on_ground, flags & 1 != 0, "flags {flags}");
    }
}

#[test]
fn waiting_packets_from_before_a_level_change_are_dropped() {
    let total = MOVE_PACKET_BUDGET + 3;
    let mut hub = standing(false, (0..total).map(status).collect());
    hub.move_packets_listened = true;
    assert_eq!(packets(&drain(&mut hub)).len(), MOVE_PACKET_BUDGET);
    let entered = hub.ticks;
    hub.guests.update(0, |g| g.level_entered = entered);
    hub.ticks += 1;
    assert!(packets(&drain(&mut hub)).is_empty());
    assert!(hub.guests[0].move_packet_queue.is_empty());
}
