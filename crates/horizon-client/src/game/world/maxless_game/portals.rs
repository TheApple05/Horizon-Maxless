//! Return routes into Maxless. Nether heights are local to the Nether.
//! Reserve the Overworld window before a portal search or dimension teleport.
use super::{Dim, Game, Result, Trip};
use crate::game::{nether_portal::Plan, respawn_anchor::RespawnConfig};
use horizon_client::maxless::BigInt;
use horizon_core::geometry::Vec3;
use std::collections::BTreeMap;

pub(in crate::game) struct Return {
    source: Dim,
    via: Arrival,
}

enum Arrival {
    Portal {
        plan: Option<Plan>,
        credits: bool,
        respawn: Option<RespawnConfig>,
    },
    Command(Trip),
}

impl Return {
    pub(in crate::game) fn attach_respawn(&mut self, pending: Option<RespawnConfig>) {
        if let Arrival::Portal { respawn, .. } = &mut self.via {
            *respawn = pending;
        }
    }
}

impl Game<'_> {
    /// Runs on the server, after the source's normal eligibility and mod checks.
    /// Delay only the return path, until all window writers finish their ticks.
    pub(in crate::game) fn queue_maxless_return(
        &mut self,
        conn: u32,
        target: Dim,
        plan: Option<Plan>,
        credits: bool,
    ) -> bool {
        if target != Dim::Overworld
            || self.level.maxless.is_none()
            || !matches!((self.dim, plan), (Dim::Nether, Some(_)) | (Dim::End, None))
        {
            return false;
        }
        self.levels.maxless_portals.insert(
            conn,
            Return {
                source: self.dim,
                via: Arrival::Portal {
                    plan,
                    credits,
                    respawn: None,
                },
            },
        );
        true
    }

    /// The dispatcher already checked command permissions, the translated
    /// coordinates, and the travel listener. The destination may require a
    /// new writer, even with no player currently in the Overworld.
    pub(in crate::game) fn queue_maxless_command(&mut self, conn: u32, source: Dim, point: Trip) {
        self.levels.maxless_portals.insert(
            conn,
            Return {
                source,
                via: Arrival::Command(point),
            },
        );
    }

    pub(in crate::game) fn maxless_return_point(&self, conn: u32, route: &Return) -> Option<Trip> {
        let guest = self.lan.as_ref()?.hub.guest(conn)?;
        if !guest.placed
            || guest.dead
            || guest.disconnect_pending
            || guest.dimension != route.source.id()
        {
            return None;
        }
        let plan = match &route.via {
            Arrival::Command(point) => return Some(point.clone()),
            Arrival::Portal { plan, .. } => plan,
        };
        if let Some(plan) = plan {
            let fallback = BigInt::from(plan.approximate.y);
            let absolute = guest.maxless_nether_return.as_ref().unwrap_or(&fallback);
            let (origin, y) = self.level.maxless.as_ref()?.locate(absolute).ok()?;
            let at = plan.approximate;
            return Some(Trip {
                origin,
                position: [f64::from(at.x) + 0.5, f64::from(y), f64::from(at.z) + 0.5],
                rotation: None,
            });
        }
        // An End vehicle exits at world spawn with all its passengers.
        self.maxless_spawn_trip(
            conn,
            guest.vehicle.is_some() || guest.saved_vehicle.is_some(),
        )
    }

    /// A return arriving at a secondary slot still uses the public Overworld
    /// name on the wire. Only the resident server keeps the slot identifier.
    pub(in crate::game) fn finish_maxless_returns(
        &mut self,
        routes: BTreeMap<u32, Return>,
        assignments: &BTreeMap<u32, Trip>,
    ) -> Result<()> {
        if routes.is_empty() {
            return Ok(());
        }
        let back = self.dim;
        for (conn, route) in routes {
            let Some(point) = assignments.get(&conn) else {
                continue;
            };
            let Some(guest) = self.lan.as_ref().and_then(|h| h.hub.guest(conn)) else {
                continue;
            };
            if guest.dead
                || !guest.placed
                || guest.disconnect_pending
                || guest.dimension != route.source.id()
            {
                continue;
            }
            let spectator = guest.spectator();
            let (dim, delta) = self
                .maxless_projection(&point.origin, point.position[1])
                .ok_or("Maxless return outside its reserved frame")?;
            let [x, y, z] = point.position;
            let at = Vec3::new(x, y + f64::from(delta), z);
            self.enter_level(route.source)?;
            let Arrival::Portal {
                mut plan,
                credits,
                mut respawn,
            } = route.via
            else {
                // Reuse the normal command transition. Its callbacks must
                // see the originating dimension and a command cause.
                self.apply_level_teleports(vec![crate::game::server_travel::LevelTeleport {
                    conn,
                    dim,
                    from: None,
                    at: [at.x, at.y, at.z],
                    rotation: point.rotation,
                    vehicle: None,
                    hurt: None,
                }]);
                continue;
            };
            if let Some(plan) = &mut plan {
                plan.dim = dim;
                plan.approximate.y = at.y.floor() as i32;
                if spectator && !self.spectator_exit_exists(plan) {
                    self.spectator_no_portal(conn);
                    continue;
                }
            }
            if let Some(saved) = &mut respawn {
                saved.dim = dim;
                saved.pos[1] = at.y.floor() as i32;
            }
            self.start_server_trip_in_frame(conn, dim, plan, credits, Some(at));
            self.trip_respawn(conn, respawn);
        }
        self.enter_level(back)?;
        Ok(())
    }
}
