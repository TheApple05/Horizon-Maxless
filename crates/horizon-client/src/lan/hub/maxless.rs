//! A vertical window change keeps the overworld, player and session alive. Its
//! local X/Z keys are reused immediately, so retire old watches and corrections
//! before sending the next position or any replacement columns.
use super::{C, Guest, Hub, ghost_blocks, play};
use crate::{
    lan::{chunk_watch, guest::ARRIVAL_GRACE, prediction::LagCredit},
    maxless::BigInt,
    raw_payloads,
};
use horizon_core::geometry::Vec3;
use horizon_protocol::packets::custom_payload::{
    CustomPayload, MAXLESS_CEILING_CHANNEL, MAXLESS_DEATH_CHANNEL, MAXLESS_ORIGIN_CHANNEL,
    MAXLESS_REJECT_USE_CHANNEL,
};

mod death;
mod parts;
pub use death::decode_death;
pub use parts::Assembly;

impl Hub {
    /// A private simulation slot is still part of the logical Overworld.
    /// Never disclose the raw sampler under a protected terrain view.
    pub fn far_terrain_protected(&self, guest: &Guest) -> bool {
        self.terrain_protected(guest.conn, &guest.dimension)
            || (guest.maxless_origin.is_some()
                && guest.dimension.as_str() != "minecraft:overworld"
                && self.terrain_protected(guest.conn, "minecraft:overworld"))
    }
}

/// Version 8 of the optional, clientbound play channel. A rebase is continuous
/// travel; a jump can be any distance, including within the current window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The immutable island spacing determines which weather layers can
    /// reach a column. Only a join needs to send it.
    Join(u16),
    Rebase,
    Jump,
    /// Do not predict a fall between the old seat and its replacement.
    Remount,
    /// The old window has stopped taking input while its writer drains.
    Hold,
}

fn negotiated(g: &Guest) -> bool {
    raw_payloads::negotiated(g.sender.payload_transport(), MAXLESS_ORIGIN_CHANNEL)
}

/// Any PlayerPosition sent after a Hold unpauses that client. A packet
/// listener can turn the player in place without changing its coordinates.
pub struct TravelHold {
    pub conn: u32,
    teleport: i32,
}

impl TravelHold {
    pub fn current(&self, hub: &Hub) -> bool {
        hub.guest(self.conn)
            .is_some_and(|g| g.teleport_counter == self.teleport)
    }

    /// The old writer is still active. Release only players who have not
    /// already received a position since the hold was sent.
    pub fn release(&self, hub: &mut Hub) {
        if let Some(i) = hub.guests.find_index_by_conn(self.conn, |g| {
            g.placed && !g.dead && !g.disconnect_pending && g.teleport_counter == self.teleport
        }) {
            let at = hub.guests[i].position;
            hub.teleport_keeping_motion(i, at);
        }
    }
}

/// Ordered play data. A Join binds the optional private supplement. A
/// move binds exactly one absolute PlayerPosition to the frame it enters.
/// A hold alone can never move the player.
#[derive(Debug, PartialEq, Eq)]
pub struct Marker {
    pub change: Change,
    pub id: i32,
    pub origin: BigInt,
}

fn check(origin: &BigInt) -> [u8; 4] {
    crc32fast::hash(&crate::maxless::wire::encode(origin)).to_be_bytes()
}

/// The ordinary path uses a signed translation, even when promotion
/// preserves the numeric origin. A jump has no distance restriction.
/// The checksum detects a lost base, never identifies stored terrain.
fn encode(change: Change, id: i32, origin: &BigInt, shift: Option<i32>) -> Vec<u8> {
    let mut data = match change {
        Change::Join(spacing) => {
            let [hi, lo] = spacing.to_be_bytes();
            vec![0, hi, lo]
        }
        Change::Rebase => vec![1],
        Change::Jump => vec![2],
        Change::Remount => vec![3],
        Change::Hold => vec![4],
    };
    if change != Change::Hold {
        data.extend_from_slice(&id.to_be_bytes());
    }
    match change {
        Change::Join(_) | Change::Jump => data.extend(crate::maxless::wire::encode(origin)),
        Change::Hold => data.extend(check(origin)),
        Change::Rebase | Change::Remount => {
            data.extend(
                shift
                    .expect("a continuous move has a translation")
                    .to_be_bytes(),
            );
            data.extend(check(origin));
        }
    }
    data
}

pub fn decode(data: &[u8], current: Option<&BigInt>) -> Option<Marker> {
    use crate::maxless::{SLAB_HEIGHT, check_frame, wire};
    let (&kind, mut tail) = data.split_first()?;
    let change = match kind {
        0 => {
            let (&word, rest) = tail.split_first_chunk::<2>()?;
            let spacing = u16::from_be_bytes(word);
            if !(128..=4096).contains(&spacing) {
                return None;
            }
            tail = rest;
            Change::Join(spacing)
        }
        1 => Change::Rebase,
        2 => Change::Jump,
        3 => Change::Remount,
        4 => Change::Hold,
        _ => return None,
    };
    if change == Change::Hold {
        let active = current?;
        return (tail == check(active)).then(|| Marker {
            change,
            id: 0,
            origin: active.clone(),
        });
    }
    let (&word, bytes) = tail.split_first_chunk::<4>()?;
    let id = i32::from_be_bytes(word);
    if id < 0 {
        return None;
    }
    let origin = if matches!(change, Change::Rebase | Change::Remount) {
        let (&word, hash) = bytes.split_first_chunk::<4>()?;
        let shift = i32::from_be_bytes(word);
        if shift % SLAB_HEIGHT != 0 || hash.len() != 4 {
            return None;
        }
        let next = current? - shift;
        if hash != check(&next) {
            return None;
        }
        next
    } else {
        wire::decode(bytes)?
    };
    check_frame(&origin).ok()?;
    Some(Marker { change, id, origin })
}

fn packets(channel: &'static str, data: Vec<u8>) -> impl Iterator<Item = C> {
    parts::split(data).into_iter().map(move |data| {
        C::CustomPayload(CustomPayload {
            channel: channel.into(),
            data,
        })
    })
}

/// Do not expose a partial application message to another player or to a
/// recording audience. Queue this owner's data under one sender lock.
fn send_frames(g: &Guest, parts: impl Iterator<Item = C>) {
    match parts
        .map(|part| part.try_encode())
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(bodies) => g.sender.send_many(bodies),
        Err(_) => g.sender.close(),
    }
}

impl Guest {
    pub(super) fn next_teleport_id(&self) -> i32 {
        self.teleport_counter.wrapping_add(1) & 0x7FFF_FFFF
    }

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
            crate::maxless::compact::status(&mut row, origin);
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
    pub fn maxless_origin(&self, i: usize, origin: &BigInt, settings: &crate::maxless::Settings) {
        let g = &self.guests[i];
        if !g.receives_packets() || !negotiated(g) {
            return;
        }
        let join = encode(
            Change::Join(settings.spacing as u16),
            g.teleport_counter,
            origin,
            None,
        );
        let marker = raw_payloads::negotiated(g.sender.payload_transport(), MAXLESS_DEATH_CHANNEL)
            .then(|| death::packet(g))
            .flatten();
        // A connection budget can close the stream part way through a
        // batch. Only complete records are acted on by the receiver.
        let parts = packets(MAXLESS_ORIGIN_CHANNEL, join).chain(
            marker
                .into_iter()
                .flat_map(|data| packets(MAXLESS_DEATH_CHANNEL, data)),
        );
        // The private death record, when present, must immediately follow
        // its join. A roof is a separate optional hint sent after that pair.
        let ceiling = settings
            .ceiling
            .as_ref()
            .filter(|_| {
                raw_payloads::negotiated(g.sender.payload_transport(), MAXLESS_CEILING_CHANNEL)
            })
            .map(|y| {
                C::CustomPayload(CustomPayload {
                    channel: MAXLESS_CEILING_CHANNEL.into(),
                    data: y.to_bytes_be().1,
                })
            });
        send_frames(g, parts.chain(ceiling));
    }

    /// Sent before waiting on storage. This marker names the current
    /// origin, has no destination and cannot commit a position change.
    pub fn maxless_hold(&self, conn: u32) -> Option<TravelHold> {
        if let Some(g) = self.guest(conn)
            && !g.credits_pending
            && negotiated(g)
            && let Some(origin) = &g.maxless_origin
        {
            g.send(&C::CustomPayload(CustomPayload {
                channel: MAXLESS_ORIGIN_CHANNEL.into(),
                data: encode(Change::Hold, 0, origin, None),
            }));
            return Some(TravelHold {
                conn,
                teleport: g.teleport_counter,
            });
        }
        None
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
        shift: Option<i32>,
    ) {
        self.maxless_shift_with_camera(i, position, origin, shift, false);
    }

    /// A continuous shift of a validated player camera keeps the watcher
    /// hidden. The game reattaches the camera after entity pairing.
    pub fn maxless_shift_with_camera(
        &mut self,
        i: usize,
        position: [f64; 3],
        origin: &BigInt,
        shift: Option<i32>,
        keep_camera: bool,
    ) {
        let keep_motion = shift.is_some();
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
            if (g.watching && !(keep_motion && keep_camera)) || g.camera_target.is_some() {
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
                let data = encode(change, g.next_teleport_id(), origin, shift);
                send_frames(g, packets(MAXLESS_ORIGIN_CHANNEL, data));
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
        packet(&bytes)
    }

    fn packet(bytes: &[u8]) -> C {
        let mut reader = Reader::new(bytes);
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

    fn settings() -> crate::maxless::Settings {
        crate::maxless::Settings {
            spacing: 513,
            ..Default::default()
        }
    }

    #[test]
    fn only_a_negotiated_bounded_join_announces_the_exact_ceiling() {
        let (mut hub, _rx) = hub_with_a_guest();
        let (origin, ceiling) = (BigInt::ZERO, (BigInt::from(1u8) << 207usize) + 137i32);
        let bounded = crate::maxless::Settings {
            ceiling: Some(ceiling.clone()),
            ..settings()
        };
        let old = peer(&mut hub, 0, &[MAXLESS_ORIGIN_CHANNEL]);
        hub.maxless_origin(0, &origin, &bounded);
        assert!(matches!(next(&old), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL));
        assert!(old.try_recv().is_err());
        let viewer = peer(
            &mut hub,
            0,
            &[MAXLESS_ORIGIN_CHANNEL, MAXLESS_CEILING_CHANNEL],
        );
        hub.maxless_origin(0, &origin, &settings());
        assert!(
            matches!(next(&viewer), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL)
        );
        assert!(viewer.try_recv().is_err());
        hub.maxless_origin(0, &origin, &bounded);
        assert!(
            matches!(next(&viewer), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL)
        );
        let C::CustomPayload(p) = next(&viewer) else {
            panic!("missing roof")
        };
        assert_eq!(p.channel, MAXLESS_CEILING_CHANNEL);
        assert_eq!(p.data, ceiling.to_bytes_be().1);
        assert!(viewer.try_recv().is_err());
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
        hub.maxless_origin(0, &BigInt::ZERO, &settings());
        assert!(missing_origin.try_recv().is_err());
        let old = peer(&mut hub, 0, &[MAXLESS_ORIGIN_CHANNEL]);
        hub.maxless_origin(0, &BigInt::ZERO, &settings());
        assert!(matches!(next(&old), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL));
        assert!(old.try_recv().is_err());

        let owner = peer(&mut hub, 0, &both);
        hub.maxless_origin(0, &BigInt::ZERO, &settings());
        assert!(matches!(next(&owner), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL));
        let C::CustomPayload(marker) = next(&owner) else {
            panic!("expected private marker");
        };
        assert_eq!(marker.channel, MAXLESS_DEATH_CHANNEL);
        assert_eq!(
            decode_death(
                &marker.data,
                hub.guests[0].teleport_counter,
                &BigInt::default()
            ),
            Some(((-1024).into(), [1, 100, -3]))
        );
        assert!(owner.try_recv().is_err());
        assert!(observer.try_recv().is_err());
        hub.maxless_origin(1, &BigInt::ZERO, &settings());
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
            hub.maxless_origin(0, &BigInt::ZERO, &settings());
            assert!(
                matches!(next(&owner), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL)
            );
            assert!(owner.try_recv().is_err());
        }
    }

    #[test]
    fn a_same_position_teleport_during_a_ruling_releases_only_its_own_maxless_hold() {
        use crate::lan::Ruling;
        let (mut hub, _old) = hub_with_a_guest();
        let rx = peer(&mut hub, 0, &[MAXLESS_ORIGIN_CHANNEL]);
        hub.guests.update(0, |g| g.maxless_origin = Some(0.into()));
        let conn = hub.guests[0].conn;
        let at = hub.guests[0].position;
        let sender = hub.guests[0].sender.clone();
        sender.set_staging(true);
        let pending = hub.maxless_hold(conn).unwrap();
        let staged = sender.take_staged();
        assert!(pending.current(&hub));
        // A listener keeps the marker and moves the player back to the
        // same place. Its ordinary position packet goes behind the marker.
        hub.teleport_command(0, at, [false; 3]);
        sender.release_ruled(staged.into_iter().map(|b| (b, Ruling::Keep)));
        // The ruling releases all staged packets together on the test channel.
        let Out::Packets(batch) = rx.try_recv().unwrap() else {
            panic!("expected the ruled batch")
        };
        let [hold, position] = batch.as_slice() else {
            panic!("expected the hold and the listener's teleport")
        };
        let C::CustomPayload(p) = packet(hold) else {
            panic!("missing hold before the teleport")
        };
        assert_eq!(p.channel, MAXLESS_ORIGIN_CHANNEL);
        assert_eq!(
            decode(&p.data, Some(&0.into())).unwrap().change,
            Change::Hold
        );
        let id = hub.guests[0].teleport_counter;
        assert!(
            matches!(packet(position), C::PlayerPosition(p) if p.teleport == id && p.position == at)
        );
        assert!(!pending.current(&hub));
        pending.release(&mut hub);
        assert!(rx.try_recv().is_err());

        // An earlier unacknowledged teleport cannot release a later hold.
        let fresh = hub.maxless_hold(conn).unwrap();
        assert!(fresh.current(&hub));
        fresh.release(&mut hub);
        assert!(matches!(next(&rx), C::CustomPayload(p) if p.channel == MAXLESS_ORIGIN_CHANNEL));
        let release = hub.guests[0].teleport_counter;
        assert_ne!(release, id);
        assert!(
            matches!(next(&rx), C::PlayerPosition(p) if p.teleport == release && p.position == at)
        );
        assert!(!fresh.current(&hub));
        assert!(rx.try_recv().is_err());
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
        hub.maxless_origin(0, &BigInt::from(1u128 << 64), &settings());
        let C::CustomPayload(join) = next(&rx) else {
            panic!("no origin")
        };
        assert_eq!(join.channel, MAXLESS_ORIGIN_CHANNEL);
        let base = BigInt::from(1u128 << 64);
        let marker = decode(&join.data, None).unwrap();
        assert_eq!(marker.change, Change::Join(513));
        assert_eq!(marker.id, hub.guests[0].teleport_counter);
        assert_eq!(marker.origin, base);
        assert!(hub.guests[0].sent_chunks.contains(&(0, 0)));
        hub.guests
            .update(0, |g| g.maxless_origin = Some(BigInt::from(1u128 << 64)));
        let pending = hub.maxless_hold(hub.guests[0].conn).unwrap();
        assert!(pending.current(&hub));
        let C::CustomPayload(hold) = next(&rx) else {
            panic!("missing pre-save hold")
        };
        assert_eq!(
            decode(&hold.data, Some(&base)).unwrap().change,
            Change::Hold
        );
        assert!(hub.guests[0].sent_chunks.contains(&(0, 0)));
        let destination = [0.5, 102.125, 0.5];
        hub.maxless_shift(
            0,
            destination,
            &BigInt::from((1u128 << 64) + 128),
            Some(-128),
        );
        let C::CustomPayload(marker) = next(&rx) else {
            panic!("no rebase marker")
        };
        let marker = decode(&marker.data, Some(&base)).unwrap();
        assert_eq!(marker.change, Change::Rebase);
        assert_eq!(marker.origin, &base + 128i32);
        let C::PlayerPosition(p) = next(&rx) else {
            panic!("no teleport")
        };
        assert_eq!(p.teleport, marker.id);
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
        hub.maxless_shift(0, [2.0, 102.0, 1.0], &128.into(), Some(-128));
        assert_eq!(hub.guests[0].saved_vehicle, Some(seat));
        assert_eq!(hub.guests[0].maxless_vehicle_root, Some(root));
        assert_eq!(hub.guests[0].vehicle_order, -3);
        hub.maxless_shift(0, [2.0, 100.0, 1.0], &256.into(), None);
        assert_eq!(hub.guests[0].saved_vehicle, None);
        assert_eq!(hub.guests[0].maxless_vehicle_root, None);
    }

    #[test]
    fn unnegotiated_client_forgets_columns_without_a_private_packet_or_respawn() {
        let (mut hub, rx) = hub_with_a_guest();
        hub.guests.update(0, |g| {
            g.sent_chunks.insert((-2, 3));
        });
        hub.maxless_origin(0, &BigInt::ZERO, &settings());
        hub.maxless_shift(0, [0.5, 72.0, 0.5], &(-128).into(), None);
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
    fn both_signs_carry_in_constant_size_and_reject_a_wrong_base() {
        for bytes in [1, 4090, 4091, 8194, 16_388] {
            let h = BigInt::from(1u8) << (bytes * 8 - 1_usize);
            for sign in [1i32, -1] {
                let old = (&h - 16) * sign;
                let new = (&h + 112) * sign;
                let hold = encode(Change::Hold, 0, &old, None);
                assert!(decode(&hold, Some(&old)).is_some());
                assert!(decode(&hold, Some(&new)).is_none());
                for change in [Change::Rebase, Change::Remount] {
                    let data = encode(change, 7, &new, Some(-128 * sign));
                    assert_eq!(hold.len() + data.len(), 18);
                    assert!(decode(&data, None).is_none());
                    assert!(decode(&data, Some(&new)).is_none());
                    let actual = decode(&data, Some(&old)).unwrap();
                    assert_eq!((actual.id, actual.change), (7, change));
                    assert_eq!(actual.origin, new);
                    let promote = encode(change, 8, &new, Some(0));
                    assert_eq!(decode(&promote, Some(&new)).unwrap().origin, new);
                }
            }
        }
    }

    #[test]
    fn negotiated_origins_carry_across_part_boundaries_without_aliasing() {
        use crate::maxless::ADDRESS_BYTES;
        use horizon_protocol::packets::custom_payload::MAXLESS_PART_LIMIT as PART;
        let (mut hub, _old) = hub_with_a_guest();
        let rx = peer(&mut hub, 0, &[MAXLESS_ORIGIN_CHANNEL]);
        let mut assembly = Assembly::default();
        for size in [2, 4091, PART - 8, PART - 7, PART - 6, PART * 2] {
            let mut bytes: Vec<u8> = (0..size).map(|v| (v * 131 + 97) as u8).collect();
            *bytes.last_mut().unwrap() &= 0xf0;
            let y = BigInt::from_signed_bytes_be(&bytes);
            for origin in [y.clone(), -y] {
                hub.maxless_origin(0, &origin, &settings());
                let data = loop {
                    let C::CustomPayload(join) = next(&rx) else {
                        panic!("missing origin part");
                    };
                    assert_eq!(join.channel, MAXLESS_ORIGIN_CHANNEL);
                    assert!(join.data.len() <= PART);
                    if let Some(data) = assembly.push(false, &join.data, ADDRESS_BYTES + 7).unwrap()
                    {
                        break data;
                    }
                };
                assert!(rx.try_recv().is_err());
                assert_eq!(data.len(), 7 + size);
                let marker = decode(&data, None).unwrap();
                assert_eq!(marker.change, Change::Join(513));
                assert_eq!(marker.origin, origin);
                let jump = encode(Change::Jump, 17, &origin, None);
                let marker = decode(&jump, None).unwrap();
                assert_eq!((marker.change, marker.id), (Change::Jump, 17));
                assert_eq!(marker.origin, origin);
                let mut redundant = data;
                redundant.insert(7, if origin < BigInt::ZERO { 0xff } else { 0 });
                assert!(decode(&redundant, None).is_none());
            }
        }
    }

    #[test]
    fn origin_parser_requires_canonical_aligned_bounded_signed_values() {
        for invalid in [
            &[][..],
            &[0],
            &[0, 0, 0, 0, 0],
            &[1, 0, 0, 0, 0, 16],
            &[3, 0, 0, 0, 0, 0],
            &[0, 0, 0, 0, 0, 1],
            &[2, 255, 255, 255, 255, 0],
            &[5, 0, 0, 0, 0, 0],
            &[0x80, 0, 0, 0, 0, 16],
        ] {
            assert!(decode(invalid, Some(&BigInt::ZERO)).is_none());
        }
        for bad in [0, 127, 4097, u16::MAX] {
            assert!(decode(&encode(Change::Join(bad), 8, &BigInt::ZERO, None), None).is_none());
        }
        let mut too_long = vec![0; crate::maxless::ADDRESS_BYTES + 8];
        too_long[1] = 1;
        too_long[7] = 1;
        assert!(decode(&too_long, None).is_none());
        for change in [Change::Hold, Change::Rebase, Change::Remount] {
            let mut data = encode(change, 0, &BigInt::ZERO, Some(0));
            for n in 0..data.len() {
                assert!(decode(&data[..n], Some(&BigInt::ZERO)).is_none());
            }
            data.push(0);
            assert!(decode(&data, Some(&BigInt::ZERO)).is_none());
        }
    }
}
