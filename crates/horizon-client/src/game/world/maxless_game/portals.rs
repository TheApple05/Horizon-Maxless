//! Return routes into Maxless. Nether heights are local to the Nether.
//! The destination Overworld slab is selected before the portal search starts.
use super::{Dim, Game, Result, Trip};
use crate::game::{nether_portal::Plan, respawn_anchor::RespawnConfig};
use horizon_client::maxless::BigInt;
use horizon_core::geometry::Vec3;
use std::collections::BTreeMap;

pub(in crate::game) struct Return {
    pub(in crate::game) source: Dim,
    pub(in crate::game) plan: Option<Plan>,
    pub(in crate::game) credits: bool,
    pub(in crate::game) respawn: Option<RespawnConfig>,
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
                plan,
                credits,
                respawn: None,
            },
        );
        true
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
        if let Some(plan) = route.plan {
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
        for (conn, mut route) in routes {
            let Some(point) = assignments.get(&conn) else {
                continue;
            };
            let Some(guest) = self.lan.as_ref().and_then(|h| h.hub.guest(conn)) else {
                continue;
            };
            if guest.dead || guest.dimension != route.source.id() {
                continue;
            }
            let spectator = guest.spectator();
            let (dim, delta) = self
                .maxless_projection(&point.origin, point.position[1])
                .ok_or("Maxless portal returned outside its reserved frame")?;
            let [x, y, z] = point.position;
            let at = Vec3::new(x, y + f64::from(delta), z);
            self.enter_level(route.source)?;
            if let Some(plan) = &mut route.plan {
                plan.dim = dim;
                plan.approximate.y = at.y.floor() as i32;
                if spectator && !self.spectator_exit_exists(plan) {
                    self.spectator_no_portal(conn);
                    continue;
                }
            }
            if let Some(saved) = &mut route.respawn {
                saved.dim = dim;
                saved.pos[1] = at.y.floor() as i32;
            }
            self.start_server_trip_in_frame(conn, dim, route.plan, route.credits, Some(at));
            self.trip_respawn(conn, route.respawn);
        }
        self.enter_level(back)?;
        Ok(())
    }
}
