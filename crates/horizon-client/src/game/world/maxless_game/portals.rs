//! Return routes into Maxless. Nether heights are local to the Nether.
//! Reserve the Overworld window before a portal search or dimension teleport.
use super::{Dim, Game, Result, Trip};
use crate::game::{nether_portal::Plan, respawn_anchor::RespawnConfig};
use horizon_client::maxless::BigInt;
use horizon_core::geometry::Vec3;
use std::{collections::BTreeMap, sync::Arc};

pub(in crate::game) struct Return {
    source: Dim,
    via: Arrival,
}

enum Arrival {
    Portal {
        plan: Option<Plan>,
        credits: bool,
        respawn: Option<RespawnConfig>,
        shared_y: Option<Arc<BigInt>>,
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
                    shared_y: None,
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

    /// A single vehicle tree can arrive only once. Snapshot the leading
    /// rider's anchor after admission, before anyone is placed. An unrelated
    /// portal, a command or a passenger refused by a mod keeps its own route.
    pub(in crate::game) fn link_maxless_riders(&mut self, vehicle: u32, riders: &[u32]) {
        if riders.len() < 2 || self.level.maxless.is_none() {
            return;
        }
        let Some(host) = &self.lan else { return };
        let accepted = |conn: &u32| {
            let g = host.hub.guest(*conn)?;
            let mount = g.vehicle?;
            let route = self.levels.maxless_portals.get(conn)?;
            let Arrival::Portal {
                plan: Some(plan), ..
            } = &route.via
            else {
                return None;
            };
            (route.source == Dim::Nether
                && g.placed
                && !g.dead
                && !g.disconnect_pending
                && g.dimension == route.source.id()
                && self.vehicle_tree_contains_mount(vehicle, mount))
            .then_some((g, plan.approximate.y))
        };
        let Some((front, fallback)) = riders
            .iter()
            .filter_map(accepted)
            .min_by_key(|(g, _)| (g.vehicle != Some(vehicle), g.vehicle_order))
        else {
            return;
        };
        let anchor = Arc::new(
            front
                .maxless_nether_return
                .clone()
                .unwrap_or_else(|| BigInt::from(fallback)),
        );
        for conn in riders {
            if let Some(route) = self.levels.maxless_portals.get_mut(conn)
                && route.source == Dim::Nether
                && let Arrival::Portal {
                    plan: Some(_),
                    shared_y,
                    ..
                } = &mut route.via
            {
                *shared_y = Some(Arc::clone(&anchor));
            }
        }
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
        let (plan, shared_y) = match &route.via {
            Arrival::Command(point) => return Some(point.clone()),
            Arrival::Portal { plan, shared_y, .. } => (plan, shared_y.as_deref()),
        };
        if let Some(plan) = plan {
            let window = self.level.maxless.as_ref()?;
            let fallback = BigInt::from(plan.approximate.y);
            let absolute = shared_y
                .or(guest.maxless_nether_return.as_ref())
                .unwrap_or(&fallback);
            // Command travel into the Nether need not leave an Overworld
            // anchor. A legal Nether Y can be outside the configured world.
            let bounded;
            let absolute = match (&window.settings.floor, &window.settings.ceiling) {
                (Some(floor), _) if absolute <= floor => {
                    bounded = floor + 1i32;
                    &bounded
                }
                (_, Some(ceiling)) if absolute >= ceiling => {
                    bounded = ceiling - 1i32;
                    &bounded
                }
                _ => absolute,
            };
            let (origin, y) = window.locate(absolute).ok()?;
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
            let at = Vec3::new(x, horizon_client::maxless::translated_y(y, delta), z);
            self.enter_level(route.source)?;
            let Arrival::Portal {
                mut plan,
                credits,
                mut respawn,
                ..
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
