//! A vertical window change keeps the overworld, player and session alive. Its
//! local X/Z keys are reused immediately, so retire old watches and corrections
//! before sending the next position or any replacement columns.
use super::{C, Guest, Hub, ghost_blocks, play};
use crate::{
    lan::{chunk_watch, guest::ARRIVAL_GRACE, prediction::LagCredit},
    maxless::{BigInt, binary_address, read_binary_origin, read_origin},
    raw_payloads,
};
use horizon_core::geometry::Vec3;
use horizon_protocol::packets::custom_payload::{
    CustomPayload, MAXLESS_DEATH_CHANNEL, MAXLESS_ORIGIN_CHANNEL, MAXLESS_REJECT_USE_CHANNEL,
    MAXLESS_WIRE_DIGITS,
};

mod death;
pub use death::decode_death;

/// Version 5 of the optional, clientbound play channel. A rebase is continuous
/// travel; a jump can be any distance, including within the current window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Change {
    Join = 0,
    Rebase = 1,
    Jump = 2,
    /// Do not predict a fall between the old seat and its replacement.
    Remount = 3,
    /// The old window has stopped taking input while its writer drains.
    Hold = 4,
}

fn negotiated(g: &Guest) -> bool {
    raw_payloads::negotiated(g.sender.payload_transport(), MAXLESS_ORIGIN_CHANNEL)
}

const BINARY: u8 = 0x80;

fn packet(change: Change, origin: &BigInt) -> C {
    let (kind, bytes) = if binary_address(origin) {
        (change as u8 | BINARY, origin.to_signed_bytes_be())
    } else {
        (change as u8, origin.to_string().into_bytes())
    };
    let mut data = Vec::with_capacity(1 + bytes.len());
    data.push(kind);
    data.extend_from_slice(&bytes);
    C::CustomPayload(CustomPayload {
        channel: MAXLESS_ORIGIN_CHANNEL.into(),
        data,
    })
}

/// Check the grammar and work bound before parsing, including on replay input.
/// An origin must be aligned to a native 16-block section.
pub fn decode(data: &[u8]) -> Option<(Change, BigInt)> {
    let (&kind, text) = data.split_first()?;
    let change = match kind & !BINARY {
        0 => Change::Join,
        1 => Change::Rebase,
        2 => Change::Jump,
        3 => Change::Remount,
        4 => Change::Hold,
        _ => return None,
    };
    if kind & BINARY != 0 {
        return Some((change, read_binary_origin(text).ok()?));
    }
    if text.len() > MAXLESS_WIRE_DIGITS + 1
        || (text.strip_prefix(b"-").unwrap_or(text).starts_with(b"0") && text != b"0")
    {
        return None;
    }
    let origin = read_origin(std::str::from_utf8(text).ok()?).ok()?;
    Some((change, origin))
}

impl Guest {
    /// The LOD offer alone does not tell a peer when to retire its tiles.
    /// Wait for a live placement in this exact window and origin support.
    pub fn can_receive_maxless_lod(&self, dimension: &str, origin: &BigInt) -> bool {
        self.placed_in(dimension)
            && !self.disconnect_pending
            && !self.credits_pending
            && self.maxless_origin.as_ref() == Some(origin)
            && negotiated(self)
    }

    /// The client can release a held item or predict a drop while a save
    /// drains. Placement may still be waiting for light after the ack.
    pub(super) fn maxless_item_hold(&self) -> bool {
        if self.landing && !self.tp_held {
            return false;
        }
        self.maxless_shift_pending
            || self.landing
                && self
                    .maxless_placement
                    .is_some_and(|(id, _)| id == self.teleport_counter)
    }

    /// Stop a stale use on a jump without firing a projectile at the
    /// new destination. Only the original continuous translation keeps
    /// normal release, even if a later teleport also preserves motion.
    pub fn maxless_cancel_release(&self) -> bool {
        self.maxless_item_hold() && self.maxless_placement != Some((self.teleport_counter, true))
    }

    /// Keep local numeric positions usable by existing controllers. JSON
    /// numbers would lose precision for large global block coordinates.
    pub fn maxless_status(&self, mut row: serde_json::Value) -> serde_json::Value {
        if let Some(origin) = &self.maxless_origin {
            row["dimension"] = "minecraft:overworld".into();
            row["origin_y"] = origin.to_string().into();
            row["window_min_y"] = crate::maxless::SHAPE.min_y.into();
            row["window_height"] = crate::maxless::SHAPE.height.into();
            row["global_y"] = crate::maxless::position_y(origin, self.position[1]).into();
        }
        row
    }
}

impl Hub {
    /// A block ack reconciles terrain only. Restore the inventory once at
    /// player sync, and tell the owner exactly which predicted use failed
    /// before acknowledging its sequence. Drops have no use sequence.
    pub(super) fn maxless_refuse_item(&mut self, i: usize, use_sequence: Option<i32>) {
        if !self.guests[i].maxless_item_hold() {
            return;
        }
        self.guests.update_nameless(i, |g| {
            g.maxless_restore_inventory = true;
            if let Some(sequence) = use_sequence
                && sequence > 0
                && negotiated(g)
                && raw_payloads::negotiated(
                    g.sender.payload_transport(),
                    MAXLESS_REJECT_USE_CHANNEL,
                )
            {
                g.send(&C::CustomPayload(CustomPayload {
                    channel: MAXLESS_REJECT_USE_CHANNEL.into(),
                    data: sequence.to_be_bytes().to_vec(),
                }));
            }
        });
    }

    /// Announce an already-entered overworld without invalidating its chunks.
    pub fn maxless_origin(&self, i: usize, origin: &BigInt) {
        let g = &self.guests[i];
        if !g.receives_packets() || !negotiated(g) {
            return;
        }
        let join = packet(Change::Join, origin);
        // Stage the two packets together on the owner's connection. The
        // client accepts the supplement only immediately after its Join.
        if raw_payloads::negotiated(g.sender.payload_transport(), MAXLESS_DEATH_CHANNEL)
            && let Some(marker) = death::packet(g)
            && let (Ok(first), Ok(second)) = (join.try_encode(), marker.try_encode())
        {
            g.sender.send_many([first, second]);
        } else {
            // Peers without the supplement still get the ordinary Join.
            g.send(&join);
        }
    }

    /// Sent before waiting on storage. This marker names the current
    /// origin, has no destination and cannot commit a position change.
    pub fn maxless_hold(&self, conn: u32) {
        if let Some(g) = self.guest(conn)
            && !g.credits_pending
            && negotiated(g)
            && let Some(origin) = &g.maxless_origin
        {
            g.send(&packet(Change::Hold, origin));
        }
    }

    /// Stop riding before saving, so a privately ridden tree is written with
    /// its chunk. A mounted client ignores its own teleport packet. Preserve
    /// the seat UUID and the original boarding order for continuous travel.
    pub fn leave_maxless_vehicle(&mut self, conn: u32, ride: Option<([i32; 4], [i32; 4])>) {
        self.update_guest(conn, |g| {
            if let Some(vehicle) = g.vehicle {
                g.send(&C::SetPassengers(play::SetPassengers {
                    vehicle: vehicle as i32,
                    passengers: Vec::new(),
                }));
                g.stop_riding();
                if let Some((seat, root)) = ride {
                    g.saved_vehicle = Some(seat);
                    g.maxless_vehicle_root = Some(root);
                    g.saved_vehicle_waited = 0;
                }
            }
        });
    }

    /// Called between player turns, after the server has adopted the new window.
    /// The teleport is absolute in local space. Normal confirmation and movement
    /// validation still apply, including when the new local Y equals the old one.
    pub fn maxless_shift(
        &mut self,
        i: usize,
        position: [f64; 3],
        origin: &BigInt,
        keep_motion: bool,
    ) {
        self.close_container_for(i);
        if self.guests[i].replay.is_some() {
            self.replay_dropped(i);
        }
        self.encoder.forget_cache();
        self.clear_terrain_cache();
        self.entities.remove(&self.config.dimension);
        self.entity_colliders.clear();
        if let Some(far) = self.far.as_mut() {
            far.forget_level();
        }
        self.lan
            .shared
            .terrain
            .retain_reveals(self.guests[i].conn, &self.config.dimension, |_| false);
        self.guests.update(i, |g| {
            g.sender.level_changing();
            if g.watching || g.camera_target.is_some() {
                g.watching = false;
                g.camera_target = None;
                g.send(&C::SetCamera(play::SetCamera {
                    camera_id: g.entity_id,
                }));
            }
            if !keep_motion && g.maxless_vehicle_root.take().is_some() {
                g.saved_vehicle = None;
                g.saved_vehicle_waited = 0;
            }
            for id in g.tracker.ids() {
                g.send(&C::RemoveEntities(play::RemoveEntities { ids: vec![id] }));
            }
            g.tracker.clear();
            g.viewed.forget_views();
            chunk_watch::unwatch_all(&mut self.chunk_watches, g);
            // Windows occupy distinct server simulation slots, all presented
            // as one Overworld. Transfer watches only after leaving the old slot.
            if g.dimension != self.config.dimension.as_str() {
                g.dimension = self.config.dimension.as_str().into();
                g.level_entered = self.ticks;
                g.view_center = None;
                g.clear_player_displacements();
            }
            if negotiated(g) {
                let change = if keep_motion && g.maxless_vehicle_root.is_some() {
                    Change::Remount
                } else if keep_motion {
                    Change::Rebase
                } else {
                    Change::Jump
                };
                g.send(&packet(change, origin));
            } else {
                // A stock client cannot interpret the origin. It still needs to
                // drop columns that will now have different contents at this X/Z.
                for &(x, z) in &g.sent_chunks {
                    g.send(&C::ForgetLevelChunk(play::ForgetLevelChunk { pos: [x, z] }));
                }
            }
            g.sent_chunks.clear();
            g.far_sent_chunks.clear();
            g.chunk_queue.clear();
            g.far_queue.clear();
            g.far_cursor = 0;
            g.far_retry = None;
            g.far_retry_deferred = false;
            g.center = None;
            g.center_sent = None;
            g.maxless_shift_pending = true;
            g.unsent_exempt_until = self.ticks + ARRIVAL_GRACE;
            g.claim_blocks = ghost_blocks::ClaimBlocks::entered(&g.dimension);
            g.collision_exclusions.clear();
            g.corrected_blocks.get_mut().clear();
            g.move_packet_queue.clear();
            g.moves.clear();
            LagCredit::park(g, self.ticks);
            if let Some(body) = g.motion.as_deref_mut() {
                let [x, y, z] = position;
                body.position = Vec3::new(x, y, z);
                body.old_position = body.position;
                body.is_passenger = false;
                body.history.clear();
                body.ground.supporting_block = None;
                if !keep_motion {
                    body.velocity = Vec3::ZERO;
                    body.fall_distance = 0.0;
                    body.ground = Default::default();
                    body.collision = Default::default();
                }
            }
            if !keep_motion {
                g.on_ground = false;
                g.rests_on_ground = false;
                g.horizontal_collision = false;
                g.vertical_collision = false;
                g.vertical_collision_below = false;
                g.known_movement = [0.0; 3];
            }
        });
        if keep_motion {
            self.teleport_keeping_motion(i, position);
        } else {
            self.teleport(i, Some(position));
        }
        self.guests.update_nameless(i, |g| {
            g.maxless_placement = Some((g.teleport_counter, keep_motion));
        });
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        lan::{Out, PlayerSender, hub::tests::hub_with_a_guest},
        raw_payloads::{Side, Transport},
    };
    use horizon_protocol::buf::Reader;
    use std::sync::{Arc, mpsc};

    fn next(rx: &mpsc::Receiver<Out>) -> C {
        let Out::Packet(bytes) = rx.try_recv().unwrap() else {
            panic!("expected a packet");
        };
        let mut reader = Reader::new(&bytes);
        C::decode(reader.varint().unwrap(), reader.rest()).unwrap()
    }

    pub(in crate::lan::hub) fn peer(
        hub: &mut Hub,
        i: usize,
        channels: &[&str],
    ) -> mpsc::Receiver<Out> {
        let transport = Transport::capture(Side::Server).unwrap();
        let accepted = transport
            .local
            .manifest
            .entries()
            .iter()
            .filter(|entry| channels.contains(&entry.id()))
            .cloned()
            .collect::<Vec<_>>();
        transport.accept(&accepted).unwrap();
        transport.finish_configuration().unwrap();
        let (tx, rx) = mpsc::channel();
        hub.guests.update(i, |g| {
            g.sender = PlayerSender::new_with_payload_transport(tx, Arc::default(), transport);
        });
        rx
    }

    #[test]
    fn maxless_lod_requires_negotiation_and_matching_placement() {
        let (mut hub, _rx) = hub_with_a_guest();
        let slot = "maxless:frame/3";
        let origin = (BigInt::from(1) << 128usize) + 16_i32;
        hub.guests.update(0, |g| {
            g.dimension = slot.into();
            g.maxless_origin = Some(origin.clone());
        });
        let _legacy = peer(&mut hub, 0, &[MAXLESS_DEATH_CHANNEL]);
        assert!(!hub.guests[0].can_receive_maxless_lod(slot, &origin));
        let _current = peer(&mut hub, 0, &[MAXLESS_ORIGIN_CHANNEL]);
        let guest = &hub.guests[0];
        assert!(guest.can_receive_maxless_lod(slot, &origin));
        assert!(!guest.can_receive_maxless_lod("minecraft:overworld", &origin));
        assert!(!guest.can_receive_maxless_lod(slot, &(&origin + 128_i32)));
        hub.guests.update(0, |g| g.credits_pending = true);
        assert!(!hub.guests[0].can_receive_maxless_lod(slot, &origin));
        hub.guests.update(0, |g| g.credits_pending = false);
        hub.guests.update(0, |g| g.placed = false);
        assert!(!hub.guests[0].can_receive_maxless_lod(slot, &origin));
    }

    #[test]
    fn distant_death_is_sent_only_to_its_owner_with_both_channels_negotiated() {
        let (mut hub, _rx) = hub_with_a_guest();
        let _old = crate::lan::hub::tests::add_broadcast_test_guest(&mut hub, 2);
        hub.guests.update(0, |g| {
            g.permission = 0;
            g.maxless_origin = Some(0.into());
            g.maxless_death_origin = Some((-1024).into());
            g.last_death = Some(("minecraft:overworld".into(), [1, 100, -3]));
        });
        hub.guests.update(1, |g| {
            g.permission = 4;
            g.maxless_origin = Some(0.into());
        });
        let both = [MAXLESS_ORIGIN_CHANNEL, MAXLESS_DEATH_CHANNEL];
        let observer = peer(&mut hub, 1, &both);
        assert!(hub.spawn_info(0, 0, 63).last_death.is_none());
        let missing_origin = peer(&mut hub, 0, &[MAXLESS_DEATH_CHANNEL]);
        hub.maxless_origin(0, &BigInt::ZERO);
        assert!(missing_origin.try_recv().is_err());
        let old = peer(&mut hub, 0, &[MAXLESS_ORIGIN_CHANNEL]);
        hub.maxless_origin(0, &BigInt::ZERO);
        assert!(matches!(next(&old), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL));
        assert!(old.try_recv().is_err());

        let owner = peer(&mut hub, 0, &both);
        hub.maxless_origin(0, &BigInt::ZERO);
        assert!(matches!(next(&owner), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL));
        let C::CustomPayload(marker) = next(&owner) else {
            panic!("expected private marker");
        };
        assert_eq!(marker.channel, MAXLESS_DEATH_CHANNEL);
        assert_eq!(
            decode_death(&marker.data, &BigInt::default()),
            Some(((-1024).into(), [1, 100, -3]))
        );
        assert!(owner.try_recv().is_err());
        assert!(observer.try_recv().is_err());
        hub.maxless_origin(1, &BigInt::ZERO);
        assert!(
            matches!(next(&observer), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL)
        );
        assert!(observer.try_recv().is_err());

        // A locally visible death, or a death outside the Maxless Overworld,
        // already travels in SpawnInfo and must not get a second marker.
        for (dimension, anchor) in [
            ("minecraft:overworld", Some(128.into())),
            ("minecraft:the_nether", None),
        ] {
            hub.guests.update(0, |g| {
                g.maxless_death_origin = anchor;
                g.last_death = Some((dimension.into(), [1, 100, -3]));
            });
            assert!(hub.spawn_info(0, 0, 63).last_death.is_some());
            hub.maxless_origin(0, &BigInt::ZERO);
            assert!(
                matches!(next(&owner), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL)
            );
            assert!(owner.try_recv().is_err());
        }
    }

    #[test]
    fn negotiated_rebase_preserves_motion_and_requeues_the_same_xz() {
        use play::relative::{DELTA_X, DELTA_Y, DELTA_Z, X, Y, Z};
        let (mut hub, _old) = hub_with_a_guest();
        let rx = peer(
            &mut hub,
            0,
            &[MAXLESS_ORIGIN_CHANNEL, MAXLESS_DEATH_CHANNEL],
        );
        hub.guests.update(0, |g| {
            g.center = Some((0, 0));
            g.sent_chunks.insert((0, 0));
            g.position = [0.5, 230.125, 0.5];
        });
        hub.maxless_origin(0, &BigInt::from(1u128 << 64));
        let C::CustomPayload(join) = next(&rx) else {
            panic!("no origin")
        };
        assert_eq!(join.channel, MAXLESS_ORIGIN_CHANNEL);
        assert_eq!(
            decode(&join.data),
            Some((Change::Join, BigInt::from(1u128 << 64)))
        );
        assert!(hub.guests[0].sent_chunks.contains(&(0, 0)));
        hub.guests
            .update(0, |g| g.maxless_origin = Some(BigInt::from(1u128 << 64)));
        hub.maxless_hold(hub.guests[0].conn);
        let C::CustomPayload(hold) = next(&rx) else {
            panic!("missing pre-save hold")
        };
        assert_eq!(
            decode(&hold.data),
            Some((Change::Hold, BigInt::from(1u128 << 64)))
        );
        assert!(hub.guests[0].sent_chunks.contains(&(0, 0)));
        let destination = [0.5, 102.125, 0.5];
        hub.maxless_shift(0, destination, &BigInt::from((1u128 << 64) + 128), true);
        let C::CustomPayload(marker) = next(&rx) else {
            panic!("no rebase marker")
        };
        assert_eq!(
            decode(&marker.data),
            Some((Change::Rebase, BigInt::from((1u128 << 64) + 128)))
        );
        let C::PlayerPosition(p) = next(&rx) else {
            panic!("no teleport")
        };
        assert_eq!(p.position, destination);
        assert_eq!(p.relatives & (X | Y | Z), 0);
        let keep = DELTA_X | DELTA_Y | DELTA_Z;
        assert_eq!(p.relatives & keep, keep);
        assert_eq!(
            hub.guests[0].awaiting_teleport,
            Some((p.teleport, destination))
        );
        assert_eq!(hub.guests[0].position, destination);
        hub.update_view(0, false);
        assert!(hub.guests[0].chunk_queue.contains(&(0, 0)));
    }

    #[test]
    fn a_flying_seat_dismounts_before_save_and_keeps_stable_ids_only_for_continuous_moves() {
        let (mut hub, rx) = hub_with_a_guest();
        let id = hub.guests[0].conn;
        let seat = [11, 12, 13, 14];
        let root = [-1, 2, 3, 4];
        hub.guests.update(0, |g| {
            g.vehicle = Some(108);
            g.vehicle_order = -3;
        });
        hub.leave_maxless_vehicle(id, Some((seat, root)));
        assert!(
            matches!(next(&rx), C::SetPassengers(p) if p.vehicle == 108 && p.passengers.is_empty())
        );
        assert_eq!(hub.guests[0].vehicle, None);
        hub.maxless_shift(0, [2.0, 102.0, 1.0], &128.into(), true);
        assert_eq!(hub.guests[0].saved_vehicle, Some(seat));
        assert_eq!(hub.guests[0].maxless_vehicle_root, Some(root));
        assert_eq!(hub.guests[0].vehicle_order, -3);
        hub.maxless_shift(0, [2.0, 100.0, 1.0], &256.into(), false);
        assert_eq!(hub.guests[0].saved_vehicle, None);
        assert_eq!(hub.guests[0].maxless_vehicle_root, None);
    }

    #[test]
    fn unnegotiated_client_forgets_columns_without_a_private_packet_or_respawn() {
        let (mut hub, rx) = hub_with_a_guest();
        hub.guests.update(0, |g| {
            g.sent_chunks.insert((-2, 3));
        });
        hub.maxless_origin(0, &BigInt::ZERO);
        hub.maxless_shift(0, [0.5, 72.0, 0.5], &(-128).into(), false);
        assert!(matches!(next(&rx), C::ForgetLevelChunk(p) if p.pos == [-2, 3]));
        assert!(matches!(next(&rx), C::PlayerPosition(p) if p.relatives == 0));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn admin_status_exposes_the_absolute_coordinate_and_hides_slot_names() {
        let (mut hub, _rx) = hub_with_a_guest();
        let input =
            serde_json::json!({"position":[4.0,96.25,3.0],"dimension":"minecraft:overworld"});
        assert_eq!(hub.guests[0].maxless_status(input.clone()), input);
        hub.guests.update(0, |g| {
            g.maxless_origin = Some(BigInt::from(-1) << 64usize);
            g.position = [4.0, 96.25, 3.0];
        });
        let row = hub.guests[0].maxless_status(
            serde_json::json!({"position":[4.0,96.25,3.0],"dimension":"maxless:frame/7"}),
        );
        assert_eq!(row["position"], input["position"]);
        assert_eq!(row["dimension"], "minecraft:overworld");
        assert_eq!(row["origin_y"], "-18446744073709551616");
        assert_eq!(row["global_y"], "-18446744073709551519.75000");
    }

    #[test]
    fn recovery_compass_only_receives_a_reachable_death_block() {
        let (mut hub, _rx) = hub_with_a_guest();
        let high = BigInt::from(1) << 500usize;
        hub.guests.update(0, |g| {
            g.maxless_origin = Some(&high + 128);
            g.maxless_death_origin = Some(high.clone());
            g.last_death = Some(("minecraft:overworld".into(), [-3, 100, 5]));
        });
        let info = hub.spawn_info_in(0, "maxless:frame/1", 0, 63);
        let death = info.last_death.unwrap();
        assert_eq!(death.dimension, "minecraft:overworld");
        assert_eq!(death.pos, [-3, -28, 5]);
        hub.guests.update(0, |g| g.maxless_origin = Some(-&high));
        assert!(hub.spawn_info(0, 0, 63).last_death.is_none());
        hub.guests.update(0, |g| g.maxless_origin = Some(high));
        assert_eq!(
            hub.spawn_info(0, 0, 63).last_death.unwrap().pos,
            [-3, 100, 5]
        );
    }

    #[test]
    fn negotiated_origins_can_carry_past_the_decimal_decoder_without_aliasing() {
        let (mut hub, _old) = hub_with_a_guest();
        let rx = peer(&mut hub, 0, &[MAXLESS_ORIGIN_CHANNEL]);
        let limit = BigInt::from(10u8).pow(MAXLESS_WIRE_DIGITS as u32);
        for origin in [limit.clone(), -limit] {
            hub.maxless_origin(0, &origin);
            let C::CustomPayload(join) = next(&rx) else {
                panic!("missing full origin");
            };
            assert!(join.data.len() < MAXLESS_WIRE_DIGITS);
            assert_eq!(decode(&join.data), Some((Change::Join, origin.clone())));
            let mut redundant = join.data;
            redundant.insert(1, if origin < BigInt::ZERO { 0xff } else { 0 });
            assert!(decode(&redundant).is_none());
            for change in [Change::Rebase, Change::Hold, Change::Jump, Change::Remount] {
                let C::CustomPayload(packet) = packet(change, &origin) else {
                    unreachable!()
                };
                assert_eq!(decode(&packet.data), Some((change, origin.clone())));
            }
        }
        for malformed in [
            vec![0x80],
            vec![0x80, 0],
            vec![0x81, 0xff, 0x80],
            vec![0x80; MAXLESS_WIRE_DIGITS],
        ] {
            assert!(decode(&malformed).is_none());
        }
    }

    #[test]
    fn origin_parser_requires_canonical_aligned_bounded_decimal() {
        assert_eq!(
            decode(b"\x00-128"),
            Some((Change::Join, BigInt::from(-128)))
        );
        assert_eq!(decode(b"\x020"), Some((Change::Jump, BigInt::from(0))));
        for invalid in [
            "", "-", "-0", "00", "+128", "128\n", "127", "12_800", "128.0",
        ] {
            assert!(decode(format!("\x01{invalid}").as_bytes()).is_none());
        }
        assert!(decode(&[]).is_none());
        assert_eq!(
            decode(b"\x03-128"),
            Some((Change::Remount, BigInt::from(-128)))
        );
        assert_eq!(
            decode(b"\x04-128"),
            Some((Change::Hold, BigInt::from(-128)))
        );
        assert!(decode(b"\x05-128").is_none());
        assert!(decode(b"\x00\xff").is_none());
        let large = format!("\x01-1{}", "0".repeat(MAXLESS_WIRE_DIGITS - 1));
        assert!(decode(large.as_bytes()).is_some());
        assert!(decode(format!("{large}0").as_bytes()).is_none());
    }
}
