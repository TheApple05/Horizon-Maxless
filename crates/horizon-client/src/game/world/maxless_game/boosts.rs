//! An Elytra rocket's attachment is live state. Ordinary rocket NBT keeps
//! its flight time and stack, but deliberately forgets who it boosts on
//! logout. A continuous window change is still the same flight.
use super::{BigInt, Game, Occupant, Result, Tag};
use crate::game::{commands::Target, persist::TransferredVehicleTree};
use horizon_client::{lan::playerdata, maxless, mobs::Who};
use horizon_core::geometry::Vec3;
use horizon_gameplay::fireworks::Rocket;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn follows(rocket: &Rocket, conn: u32) -> bool {
    rocket.attached && rocket.guest == Some(conn) && rocket.owner == Some(Who::Player)
}

pub(super) struct Boosts {
    player: u128,
    trees: Vec<(Tag, TransferredVehicleTree)>,
}

fn project(tag: &mut Tag, delta: i32, player: u128) -> Result<()> {
    if delta != 0 {
        maxless::storage::shift_entity(tag, delta)?;
    }
    // The game is outside any guest's turn. The saved owner must be this
    // rocket's player, even if another player's profile owns level.dat.
    if let Tag::Compound(fields) = tag {
        fields.insert(
            "Owner".into(),
            Tag::IntArray(playerdata::uuid_ints(player).to_vec()),
        );
    }
    Ok(())
}

fn resume(rocket: &mut Rocket, player: u128, conn: u32, guest: Option<(u128, [f64; 3])>) {
    let Some((_, [x, y, z])) = guest.filter(|(uuid, _)| *uuid == player) else {
        // A departure during transfer must not credit a different player.
        rocket.set_owner(None, Some(playerdata::uuid_ints(player)), None);
        return;
    };
    rocket.set_owner(Some(Who::Player), None, Some(conn));
    rocket.attached = true;
    // The last pre-shift rocket tick can be a movement packet behind the
    // glider. Start tracking at the glider's new position from the outset.
    rocket.position = Vec3::new(x, y, z);
    rocket.previous = rocket.position;
}

impl Game<'_> {
    /// Take the whole live tree out before a retiring writer saves it.
    /// It must not also arrive later as a detached rocket from a chunk.
    pub(super) fn take_maxless_boosts(
        &mut self,
        gliding: Vec<(&Occupant, &BigInt)>,
        staying: &BTreeSet<&BigInt>,
    ) -> Result<BTreeMap<u32, Boosts>> {
        let mut transfers = BTreeMap::new();
        let mut flush = Vec::new();
        for (guest, next) in gliding {
            let conn = guest.conn;
            self.enter_level(guest.dim)?;
            let Some(player) = self
                .lan
                .as_ref()
                .and_then(|h| h.hub.guest(conn))
                .map(|g| g.uuid)
            else {
                continue;
            };
            let delta = i32::try_from(&guest.old - next)?;
            let ids: Vec<_> = self
                .rockets
                .iter()
                .filter(|r| {
                    follows(r, conn) && !self.persist.removals.contains(&Target::Rocket(r.id))
                })
                .map(|r| r.id)
                .collect();
            let mut trees = Vec::new();
            for id in ids {
                // Never split a mounted entity from a different vehicle's tree.
                if self.passenger_object_vehicle(id).is_some() {
                    continue;
                }
                let Some((mut tag, state)) = self.take_vehicle_tree_transfer(id) else {
                    continue;
                };
                project(&mut tag, delta, player)?;
                self.remove_portal_vehicle_tree(id);
                trees.push((tag, state));
            }
            if !trees.is_empty() {
                self.native_leaves_flush();
                if delta != 0 && staying.contains(&guest.old) && !flush.contains(&guest.dim) {
                    flush.push(guest.dim);
                }
                transfers.insert(conn, Boosts { player, trees });
            }
        }
        // If other players keep a writer alive, its normal close barrier
        // won't run. Retire any earlier autosave before a second writer can
        // save the same UUID. Ordinary solo shifts need no extra I/O.
        for dim in flush {
            self.enter_level(dim)?;
            self.save_entities(true)?;
        }
        Ok(transfers)
    }

    pub(super) fn resume_maxless_boosts(&mut self, conn: u32, active: Boosts) -> Result<()> {
        let guest = self
            .lan
            .as_ref()
            .and_then(|h| h.hub.guest(conn))
            .filter(|g| {
                g.placed && !g.dead && !g.disconnect_pending && g.dimension == self.dim.id()
            })
            .map(|g| (g.uuid, g.position));
        for (tag, state) in active.trees {
            // Use the new runtime id assigned by the native tree loader.
            // The first tracking metadata must already name the player.
            let restored = self
                .restore_vehicle_tree_state(tag, state)
                .ok_or("Could not restore the Maxless firework tree")?;
            let rocket = self
                .rockets
                .iter_mut()
                .find(|r| r.id == restored.root)
                .ok_or("Missing transferred Maxless firework")?;
            resume(rocket, active.player, conn, guest);
        }
        self.native_joins_flush(false, 0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::entity_nbt;

    #[test]
    fn maxless_boost_reprojects_passengers_without_resetting_flight_or_persisting_attachment() {
        let uuid = [11, 22, 33, 44];
        let rider = [55, 66, 77, 88];
        let player = 0x1234_5678_9abc_def0_u128;
        let mut shot = Rocket::remote(51, Vec3::new(0.5, 223.75, 0.5), Vec3::new(0.0, 1.5, 0.0));
        shot.set_owner(Some(Who::Player), None, Some(7));
        shot.attached = true;
        shot.life = 5;
        shot.lifetime = 47;
        assert!(follows(&shot, 7));
        assert!(!follows(&shot, 8));
        let child = Rocket::remote(52, Vec3::new(0.5, 224.25, 0.5), Vec3::ZERO);
        let mut tag = shot.to_nbt(uuid, Some([1; 4]), None);
        let Tag::Compound(fields) = &mut tag else {
            panic!()
        };
        fields.insert(
            "Passengers".into(),
            Tag::List(vec![child.to_nbt(rider, None, None)]),
        );
        project(&mut tag, -112, player).unwrap();
        assert_eq!(entity_nbt::uuid(&tag), Some(uuid));
        let Some(Tag::List(children)) = tag.get("Passengers") else {
            panic!()
        };
        assert_eq!(children.len(), 1);
        assert_eq!(entity_nbt::uuid(&children[0]), Some(rider));
        assert_eq!(entity_nbt::position(&children[0]).unwrap().y, 112.25);
        let saved = entity_nbt::firework_rocket_from_nbt(&tag, None).unwrap();
        assert_eq!(saved.owner_uuid, Some(playerdata::uuid_ints(player)));
        let mut arrived = Rocket::from_nbt(saved);
        assert_eq!(arrived.position.y, 111.75);
        assert!(!arrived.attached);
        resume(&mut arrived, player, 7, Some((player, [0.5, 112.25, 0.5])));
        assert!(follows(&arrived, 7));
        assert_eq!((arrived.life, arrived.lifetime), (5, 47));
        assert_eq!(arrived.velocity, shot.velocity);
        assert_eq!(arrived.position.y, 112.25);
        assert_eq!(arrived.previous, arrived.position);

        // A real logout has no live transfer. Do not reattach to a new session.
        let tag = arrived.to_nbt(uuid, Some(playerdata::uuid_ints(player)), None);
        let reloaded = Rocket::from_nbt(entity_nbt::firework_rocket_from_nbt(&tag, None).unwrap());
        assert!(!reloaded.attached && reloaded.guest.is_none());
    }

    #[test]
    fn maxless_boost_never_attaches_a_free_rocket_or_a_reused_connection() {
        let mut free = Rocket::remote(52, Vec3::ZERO, Vec3::ZERO);
        free.set_owner(Some(Who::Player), None, Some(7));
        assert!(!follows(&free, 7));
        for guest in [None, Some((88, [0.5, 110.0, 0.5]))] {
            resume(&mut free, 77, 7, guest);
            assert!(!free.attached);
            assert_eq!((free.guest, free.owner), (None, None));
            assert_eq!(free.owner_uuid, Some(playerdata::uuid_ints(77)));
            assert_eq!(free.position, Vec3::ZERO);
        }
    }
}
