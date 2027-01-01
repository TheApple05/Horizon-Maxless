//! The Maxless Overworld. The level tick is the only owner that can publish
//! a different frame. Every streaming worker and writer has an immutable one.
use super::{Dim, Game, Level, Options, Result};
use horizon_client::{
    lan,
    maxless::{self, BigInt, Window},
    save,
};
use horizon_core::nbt::Tag;
use horizon_world::dimension_type::DimensionFacts;
use std::{path::Path, sync::Arc};

pub(super) type ViewerLod = (
    Arc<dyn horizon_client::streaming::LodSource>,
    Option<horizon_client::lod::VerticalSource>,
);

/// At most one request belongs to the renderer. A new frame, disconnect,
/// LOD off or a world change drops the strong reference. A stale task on the
/// integrated server can then neither start sampling nor publish to a new view.
pub(super) struct ViewRequest {
    level: Dim,
    origin: BigInt,
    result: std::sync::OnceLock<Option<ViewerLod>>,
}

impl ViewRequest {
    fn matches(&self, level: Dim, origin: &BigInt) -> bool {
        self.level == level && &self.origin == origin
    }
}

impl Game<'_> {
    /// Poll while the old scene remains on screen. Unlike initial world entry,
    /// ordinary shifts must not wait on the server to finish its current tick.
    pub(super) fn poll_maxless_view(&mut self) -> Option<ViewerLod> {
        let server = self.integrated.as_ref()?;
        let level = self.dim;
        let pending = self.lod_view.take();
        let origin = self.remote_y_origin()?;
        if let Some(request) = pending
            && request.matches(level, origin)
        {
            match request.result.get() {
                Some(Some(source)) => return Some(source.clone()),
                Some(None) => {} // Placement on the server can be a step ahead.
                None => {
                    if !server.stopped() {
                        self.lod_view = Some(request);
                    }
                    return None;
                }
            }
        }
        let request = Arc::new(ViewRequest {
            level,
            origin: origin.clone(),
            result: std::sync::OnceLock::new(),
        });
        let reply = Arc::downgrade(&request);
        if server.post(move |game| {
            if let Some(request) = reply.upgrade() {
                let source = game.viewer_lod_source(level, Some(&request.origin));
                let _ = request.result.set(source);
            }
        }) {
            self.lod_view = Some(request);
        }
        None
    }
}

/// Refuse a change of storage type before any legacy migration, data fixer
/// or fallback of level.dat can modify a pre-existing world.
pub(super) fn preflight(root: &Path, requested: bool) -> Result<()> {
    let store = root.join("maxless/terrain.sqlite3");
    if store.try_exists()? {
        // Read the actual header before any recovery, migration or session
        // lock might modify this world. The locked open rechecks the identity.
        let header = save::read_current_level_dat(root).ok_or("Missing Maxless world metadata")?;
        let data = header.get("Data").ok_or("Missing Maxless world metadata")?;
        let recipe = data
            .get(maxless::WORLD_TAG)
            .ok_or("Missing Maxless world metadata")?;
        Window::from_tag(recipe)?;
    } else if root.join("maxless/terrain.sqlite3-wal").try_exists()? {
        return Err("Maxless terrain is missing. Restore the complete world from backup.".into());
    }
    if requested && !store.is_file() {
        for file in [
            "level.dat",
            "level.dat_old",
            "maxless",
            "region",
            "dimensions",
            "playerdata",
        ] {
            if root.join(file).try_exists()? {
                return Err("Choose a new world name to create a Maxless world. The existing save was left intact.".into());
            }
        }
    }
    Ok(())
}

pub(super) fn prepare(
    root: &Path,
    level: &mut Level,
    created: bool,
    options: &Options,
) -> Result<()> {
    let stored = root.join("maxless").is_dir()
        && (root.join("maxless/terrain.sqlite3").try_exists()?
            || root.join("maxless/terrain.sqlite3-wal").try_exists()?);
    let orphan_marker = || {
        save::read_current_level_dat(root).is_some_and(|header| {
            header.get("Data").is_some_and(|data| {
                data.get(maxless::WORLD_TAG).is_some()
                    || data.get("MaxlessSeed").is_some()
                    || save::text(data.get("Version").and_then(|tag| tag.get("Series"))).as_deref()
                        == Some(maxless::SERIES)
            })
        })
    };
    if created {
        if stored || root.join("level.dat").try_exists()? {
            // A missing settings record must never install a new seed over an old store.
            if stored || options.maxless.is_some() || orphan_marker() {
                return Err("Maxless world metadata is missing or unreadable".into());
            }
            return Ok(());
        }
        if let Some(settings) = &options.maxless {
            level.maxless = Some(Window::new(settings.clone())?);
        }
        return Ok(());
    }
    let Some(frame) = &mut level.maxless else {
        if stored || options.maxless.is_some() || orphan_marker() {
            return Err(
                "Maxless requires a new world. Choose a new world name to keep this save intact."
                    .into(),
            );
        }
        return Ok(());
    };
    if !stored || !root.join("maxless/terrain.sqlite3").is_file() || save::is_native_world(root) {
        return Err("Maxless terrain is missing. Restore the complete world from backup.".into());
    }
    let header = save::read_current_level_dat(root).ok_or("Missing Maxless level data")?;
    let data = header.get("Data").ok_or("Missing Maxless metadata")?;
    let series = save::text(data.get("Version").and_then(|tag| tag.get("Series")));
    let seed = save::world_gen_settings(root)
        .as_ref()
        .and_then(save::world_gen_seed);
    if series.as_deref() != Some(maxless::SERIES)
        || seed.is_none()
        || seed.map(Tag::Long).as_ref() != data.get("MaxlessSeed")
    {
        return Err(
            "Maxless version or seed mismatch. Restore the complete world from backup.".into(),
        );
    }
    maxless::storage::Store::verify_world(root, seed.ok_or("Missing Maxless seed")?, frame)?;
    if options.test_terrain
        || options
            .maxless
            .as_ref()
            .is_some_and(|s| s != &frame.settings && *s != maxless::Settings::default())
    {
        return Err("Maxless terrain settings cannot be changed on an existing world".into());
    }
    // Pos and origin are written together. A crash between the player and
    // metadata writes cannot pair an old player position with a new origin.
    if !options.execution_role.is_dedicated_server()
        && let Some(origin) = &level.maxless_player_origin
    {
        frame.origin.clone_from(origin);
    }
    Ok(())
}

#[path = "maxless_game/boosts.rs"]
mod boosts;
#[path = "maxless_game/portals.rs"]
pub(super) mod portals;

#[derive(Clone)]
pub(super) struct Trip {
    pub(super) origin: BigInt,
    pub(super) position: [f64; 3],
    pub(super) rotation: Option<[f32; 2]>,
}

/// Keep the already announced travel hold in effect until the retiring
/// writer's players have reached disk. A failed save discards the pending
/// placement before shutdown can flush it to the client.
struct Departure {
    players: std::collections::BTreeSet<u32>,
    packets: lan::CheckpointBatch,
}

struct Occupant {
    conn: u32,
    position: [f64; 3],
    keep: bool,
    rotation: Option<[f32; 2]>,
    placed: bool,
    dim: Dim,
    old: BigInt,
}

/// A returning player has a final position. A new player has a search
/// suggestion and may be waiting on a candidate in a now-retired level.
fn align_login(
    position: [f64; 3],
    changed: bool,
    returning: bool,
    finder: &mut Option<horizon_client::world_spawn::PlayerSpawnFinder>,
    spawn: &mut [f64; 3],
    chosen: &mut Option<[f64; 3]>,
) {
    if returning {
        *chosen = Some(position);
    } else {
        *spawn = position;
        if changed {
            *finder = None;
            *chosen = None;
        }
    }
}

/// Subtract the exact signed origins before narrowing to a local offset.
/// Fitting in i32 is insufficient: the destination must actually be loaded.
fn projection<'a>(
    origin: &BigInt,
    y: f64,
    windows: impl IntoIterator<Item = (Dim, &'a BigInt)>,
) -> Option<(Dim, i32)> {
    windows.into_iter().find_map(|(dim, base)| {
        let offset = i32::try_from(origin - base).ok()?;
        maxless::covers(maxless::translated_y(y, offset)).then_some((dim, offset))
    })
}

/// A registered player view can be served by a private Overworld slot.
/// Far samples have local Y coordinates, so an overlapping but inexact
/// owner is just as invalid as an unrelated dimension. A join may still
/// be waiting for its origin when a player body first appears.
fn viewer_level<'a>(
    level: Dim,
    origin: Option<&BigInt>,
    mut windows: impl Iterator<Item = (Dim, &'a BigInt)>,
) -> Option<Dim> {
    match origin {
        Some(at) if level == Dim::Overworld => {
            windows.find_map(|(dim, base)| (base == at).then_some(dim))
        }
        Some(_) => None,
        None => (!windows.any(|(dim, _)| dim == level)).then_some(level),
    }
}

/// Slots have private level keys but share the live Overworld's type. The
/// normal fallback for an unknown key is the *vanilla* Overworld instead.
fn register_slot(id: &str, overworld: &'static DimensionFacts) -> Result<Dim> {
    debug_assert!(maxless::slot_name(id));
    Dim::add_extra(id);
    let Some(dim) = Dim::extra(id) else {
        Dim::remove_extra(id);
        return Err("Maxless slot registration failed".into());
    };
    DimensionFacts::add_level(dim.level().key(), overworld);
    Ok(dim)
}

pub(super) fn unregister_slot(dim: Dim) {
    debug_assert!(maxless::slot_name(dim.id()));
    DimensionFacts::remove_level(dim.level().key());
    Dim::remove_extra(dim.id());
}

impl Game<'_> {
    /// Death and a living player's return from the End share a destination.
    /// A missing bed or anchor always selects the world spawn instead.
    pub(super) fn maxless_spawn_trip(&self, conn: u32, world: bool) -> Option<Trip> {
        let frame = self.level.maxless.as_ref()?;
        let guest = self.lan.as_ref()?.hub.guest(conn)?;
        let personal = !world && (guest.spawn.is_some() || guest.respawn_elsewhere.is_some());
        let position = if !personal {
            if self.level.spawn_dimension() != Dim::Overworld.id() {
                return None;
            }
            self.world_spawn_position()
        } else if let Some(saved) = &guest.respawn_elsewhere {
            if saved.0 != Dim::Overworld.id() && !maxless::slot_name(&saved.0) {
                return None;
            }
            let [x, y, z] = saved.1;
            [f64::from(x) + 0.5, f64::from(y), f64::from(z) + 0.5]
        } else {
            guest.spawn?
        };
        let origin = guest
            .maxless_respawn_origin
            .as_ref()
            .filter(|_| personal)
            .unwrap_or(&frame.spawn_origin)
            .clone();
        Some(Trip {
            origin,
            position,
            rotation: None,
        })
    }

    pub(super) fn maxless_respawn_needed(&self, conn: u32) -> bool {
        let Some(target) = self.maxless_spawn_trip(conn, false) else {
            return false;
        };
        let Some(g) = self.lan.as_ref().and_then(|host| host.hub.guest(conn)) else {
            return false;
        };
        g.dead
            && self
                .maxless_projection(&target.origin, target.position[1])
                .is_none_or(|(dim, _)| g.maxless_origin.is_some() && g.dimension != dim.id())
    }

    /// Saved spawn coordinates are local to the origin paired with them, not
    /// necessarily local to the slot selected for the respawning player.
    pub(super) fn maxless_spawn_projection(&self, conn: u32, world: bool) -> Option<(Dim, i32)> {
        let point = self.maxless_spawn_trip(conn, world)?;
        self.maxless_projection(&point.origin, point.position[1])
    }

    pub(super) fn maxless_projection(&self, origin: &BigInt, y: f64) -> Option<(Dim, i32)> {
        self.level.maxless.as_ref()?;
        projection(origin, y, self.maxless_origins())
    }

    fn maxless_origins(&self) -> impl Iterator<Item = (Dim, &BigInt)> {
        self.level
            .maxless
            .iter()
            .map(|main| (Dim::Overworld, &main.origin))
            .chain(
                self.levels
                    .maxless_windows
                    .iter()
                    .map(|(&dim, frame)| (dim, &frame.origin)),
            )
    }

    /// Recheck on mod selection changes and after placement. A stationary
    /// viewer can lose access without receiving a new position packet.
    pub(super) fn refresh_maxless_view_policy(&self) {
        if self.level.maxless.is_some()
            && let (Some(server), Some(host)) = (&self.serving, &self.lan)
        {
            let blocked = host
                .hub
                .online_players()
                .find(|g| g.uuid == server.owner)
                .is_some_and(|g| host.hub.far_terrain_protected(g));
            server.set_maxless_view_blocked(blocked);
        }
    }

    /// Resolve the frame and clone its source on the same server tick.
    /// The display client never learns the recyclable private slot name.
    pub(super) fn viewer_lod_source(
        &self,
        level: Dim,
        origin: Option<&BigInt>,
    ) -> Option<ViewerLod> {
        let owner = viewer_level(level, origin, self.maxless_origins())?;
        let mut adjacent = None;
        if origin.is_some() {
            let host = self.lan.as_ref()?;
            let uuid = host.owner.as_ref()?.uuid;
            let guest = host.hub.online_players().find(|g| g.uuid == uuid)?;
            if !guest.placed
                || guest.maxless_origin.as_ref() != origin
                || guest.dimension != owner.id()
                || host.hub.far_terrain_protected(guest)
            {
                return None;
            }
            adjacent = self.adjacent_lod_source(owner);
        }
        Some((self.lod_source_in(owner)?, adjacent))
    }

    fn adjacent_lod_source(&self, owner: Dim) -> Option<horizon_client::lod::VerticalSource> {
        let save = Arc::downgrade(&self.save_in(owner)?);
        let view = self.maxless_frame(owner)?;
        let frame = Arc::new(view.clone());
        let sky = frame.clone();
        let seed = self.level.seed;
        let assets = self.pack.assets.clone();
        let biomes = Arc::clone(self.world_biomes.as_ref().unwrap_or(self.res.biomes()));
        Some(
            horizon_client::lod::VerticalSource::new(
                &self.levels.maxless_view_scope,
                maxless::SHAPE,
                |dy| view.adjacent_visible(dy, self.maxless_origins().map(|(_, origin)| origin)),
                move |dy, visible| {
                    let save = save.upgrade()?;
                    match save.adjacent_lod(
                        &frame,
                        seed,
                        dy,
                        visible,
                        assets.clone(),
                        biomes.clone(),
                    ) {
                        Ok(source) => Some(source),
                        Err(e) => {
                            log::warn!(
                                "Maxless: could not open the adjacent terrain at offset {dy}: {e}"
                            );
                            None
                        }
                    }
                },
            )
            .with_surface(maxless::terrain::mainland_surface(&sky.origin))
            .with_islands(move |distance| {
                maxless::terrain::distant_islands(seed, &sky.origin, &sky.settings, distance)
            }),
        )
    }

    /// Resolve server play, command and streaming against the same signed
    /// address. Only the primary cursor is written to level.dat.
    pub(super) fn maxless_frame(&self, dim: Dim) -> Option<&Window> {
        if dim == Dim::Overworld {
            self.level.maxless.as_ref()
        } else {
            self.levels.maxless_windows.get(&dim)
        }
    }

    fn refresh_maxless_guests(&mut self) {
        let Some(frame) = &self.level.maxless else {
            return;
        };
        let Some(host) = self.lan.as_mut() else {
            return;
        };
        for i in 0..host.hub.guests.len() {
            let guest = &host.hub.guests[i];
            if !guest.placed || guest.credits_pending {
                continue;
            }
            let conn = guest.conn;
            let dim = Dim::from_name(guest.dimension);
            let current = if dim == Dim::Overworld {
                Some(frame)
            } else {
                self.levels.maxless_windows.get(&dim)
            };
            match (current, &guest.maxless_origin) {
                (Some(window), None) => {
                    host.hub
                        .update_guest(conn, |g| g.maxless_origin = Some(window.origin.clone()));
                    host.hub.maxless_origin(i, &window.origin, &window.settings);
                }
                (None, Some(_)) => {
                    host.hub.update_guest(conn, |g| g.maxless_origin = None);
                }
                _ => {}
            }
        }
    }

    /// An incoming Nether or End player must stay on the server thread
    /// until this tick's destination windows have been assigned.
    pub(super) fn maxless_placement_pending(&self, conn: u32) -> bool {
        self.levels.maxless_respawns.contains(&conn)
            || self.levels.maxless_fallbacks.contains_key(&conn)
            || self.levels.maxless_portals.contains_key(&conn)
    }

    pub(super) fn tick_maxless(&mut self) -> Result<()> {
        self.refresh_maxless_guests();
        let revive = std::mem::take(&mut self.levels.maxless_respawns);
        let mut fallbacks = std::mem::take(&mut self.levels.maxless_fallbacks);
        let mut trips = std::mem::take(&mut self.levels.maxless_trips);
        let mut portals = std::mem::take(&mut self.levels.maxless_portals);
        let Some(host) = &self.lan else { return Ok(()) };
        trips.retain(|&conn, _| {
            host.hub
                .guest(conn)
                .is_some_and(|g| g.placed && !g.dead && g.maxless_origin.is_some())
        });
        portals.retain(|&conn, route| {
            let Some(target) = self.maxless_return_point(conn, route) else {
                return false;
            };
            trips.insert(conn, target);
            true
        });
        // Respawn already replaced the body when its bed proved unusable.
        // Reserve its world spawn alongside deaths and commands. A later
        // command supersedes the unfinished fallback as on a normal trip.
        fallbacks.retain(|&conn, _| {
            if !host
                .hub
                .guest(conn)
                .is_some_and(|g| g.placed && !g.dead && !g.disconnect_pending)
            {
                return false;
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = trips.entry(conn)
                && let Some(destination) = self.maxless_spawn_trip(conn, true)
            {
                slot.insert(destination);
                return true;
            }
            false
        });
        for &conn in &revive {
            if host.hub.guest(conn).is_some_and(|g| g.dead)
                && let Some(destination) = self.maxless_spawn_trip(conn, false)
            {
                trips.insert(conn, destination);
            }
        }
        // No world-coordinate arithmetic, allocation or storage access on an
        // ordinary interior tick. The queue also covers a returning player who
        // logged out in a different window from the host.
        let needs = !trips.is_empty()
            || host.hub.guests.iter().any(|g| {
                let Some(origin) = &g.maxless_origin else {
                    return false;
                };
                if !g.placed {
                    return self.pending_spawns.iter().any(|p| p.0 == g.conn)
                        && self
                            .maxless_frame(Dim::from_name(g.dimension))
                            .map(|w| &w.origin)
                            != Some(origin);
                }
                let Some(frame) = self.maxless_frame(Dim::from_name(g.dimension)) else {
                    return false;
                };
                g.health > 0.0
                    && g.client_loaded()
                    && !self.on_server_trip(g.conn)
                    && (frame.needs_shift(g.position[1], host.hub.guests.len() == 1)
                        || frame.clamped_y(g.position[1]).is_some())
            })
            || self.levels.maxless_windows.keys().any(|dim| {
                !host.hub.guests.iter().any(|g| g.dimension == dim.id())
                    && !self.vehicle_waits_in(*dim)
            });
        let mut departure = None;
        if needs && !self.place_maxless(&trips, &mut departure)? {
            // No writer retired. Recompute the routes on the next tick,
            // keeping any newer requests from an outgoing packet hook.
            trips.retain(|conn, _| {
                !portals.contains_key(conn)
                    && !revive.contains(conn)
                    && !fallbacks.contains_key(conn)
            });
            self.levels.maxless_respawns.extend(revive);
            fallbacks.append(&mut self.levels.maxless_fallbacks);
            portals.append(&mut self.levels.maxless_portals);
            trips.append(&mut self.levels.maxless_trips);
            self.levels.maxless_fallbacks = fallbacks;
            self.levels.maxless_portals = portals;
            self.levels.maxless_trips = trips;
            return Ok(());
        }
        self.finish_maxless_returns(portals, &trips)?;
        for (conn, fallback) in fallbacks {
            self.finish_maxless_spawn(conn, fallback)?;
        }
        if !revive.is_empty() {
            let back = self.dim;
            for conn in revive {
                if let Some(g) = self.lan.as_ref().and_then(|h| h.hub.guest(conn)) {
                    let dim = Dim::from_name(g.dimension);
                    self.enter_level(dim)?;
                    self.guest_respawn(conn);
                }
            }
            self.enter_level(back)?;
        }
        // A departing body that was still dead during placement has now
        // been replaced. Persist the live inventory and its final origin
        // together after the old writer's container and item writes.
        if let Some(Departure { players, packets }) = departure {
            self.checkpoint_maxless_players(&players)?;
            packets.commit();
        }
        Ok(())
    }

    fn maxless_layout_balanced(&self) -> bool {
        let Some(host) = &self.lan else { return false };
        if host.hub.guests.len() < 2
            || std::iter::once(Dim::Overworld)
                .chain(self.levels.maxless_windows.keys().copied())
                .any(|dim| self.vehicle_waits_in(dim))
        {
            return false;
        }
        let mut live = Vec::with_capacity(host.hub.guests.len());
        for guest in host.hub.guests.iter() {
            let Some(old) = &guest.maxless_origin else {
                continue;
            };
            let Some(frame) = self.maxless_frame(Dim::from_name(guest.dimension)) else {
                return false;
            };
            let y = guest.position[1];
            if !guest.placed
                || !maxless::covers(y)
                || frame.clamped_y(y).is_some()
                || &frame.origin != old
            {
                return false;
            }
            live.push((&frame.origin, y.floor() as i32));
        }
        maxless::placement::balanced_live(&mut live, self.levels.maxless_windows.len() + 1)
    }

    /// The LAN tick already ruled on outgoing packets. A watched Hold must
    /// get its turn before a slow save, while the level is still intact.
    /// A listener can move or remove a player, invalidating our assignment.
    fn rule_maxless_holds(
        &mut self,
        occupants: &[Occupant],
        holds: &[lan::hub::maxless::TravelHold],
    ) -> bool {
        let Some(host) = &self.lan else { return false };
        if !holds
            .iter()
            .any(|h| host.hub.guest(h.conn).is_some_and(|g| g.sender.staging()))
        {
            return true;
        }
        let count = host.hub.guests.len();
        self.rule_outgoing_packets();
        let Some(host) = &mut self.lan else {
            return false;
        };
        if host.hub.guests.len() == count
            && holds.iter().all(|h| h.current(&host.hub))
            && occupants.iter().all(|p| {
                host.hub.guest(p.conn).is_some_and(|g| {
                    g.placed == p.placed
                        && g.dimension == p.dim.id()
                        && g.maxless_origin.as_ref() == Some(&p.old)
                        && (!p.keep || g.position == p.position)
                })
            })
        {
            return true;
        }
        for hold in holds {
            hold.release(&mut host.hub);
        }
        false
    }

    /// Select all destinations before transferring a writer. Pending logins
    /// participate in the same plan, preventing a stale player.dat from being
    /// decoded against another guest's altitude.
    /// A pending vehicle transfer or a change during a packet hook can
    /// require a new plan before any writer changes hands.
    fn place_maxless(
        &mut self,
        requested: &std::collections::BTreeMap<u32, Trip>,
        departure: &mut Option<Departure>,
    ) -> Result<bool> {
        let Some(host) = &self.lan else {
            return Ok(true);
        };
        if requested.is_empty() && self.maxless_layout_balanced() {
            return Ok(true);
        }
        let mut occupants = Vec::new();
        let mut points = Vec::new();
        let mut direct = None;
        for guest in host.hub.guests.iter() {
            let Some(old) = &guest.maxless_origin else {
                continue;
            };
            if !guest.placed && !self.pending_spawns.iter().any(|p| p.0 == guest.conn) {
                continue;
            }
            let dim = Dim::from_name(guest.dimension);
            let Some(frame) = self.maxless_frame(dim) else {
                continue;
            };
            let command = requested.get(&guest.conn);
            let mut position = command.map_or(guest.position, |t| t.position);
            let mut origin = command.map_or(old, |t| &t.origin);
            let mut keep = command.is_none();
            if command.is_none()
                && guest.placed
                && let Some(boundary) = frame.clamped_y(position[1])
            {
                origin = &frame.origin;
                position[1] = boundary;
                keep = false;
            }
            let y = position[1];
            if !y.is_finite() || y.abs() > 30_000_000.0 {
                return Err("Invalid local Maxless player position".into());
            }
            let ground = y.floor();
            if keep
                && guest.placed
                && host.hub.guests.len() == 1
                && requested.is_empty()
                && dim == Dim::Overworld
                && self.levels.maxless_windows.is_empty()
                && !self.vehicle_waits_in(dim)
                && origin == &frame.origin
            {
                direct = frame.solo_step(ground as i32);
            }
            if direct.is_none() {
                let absolute = origin + ground as i64;
                let preference = if command.is_none() && guest.placed {
                    frame
                        .recenter(y)
                        .map_or_else(|| origin.clone(), |(base, _)| base)
                } else {
                    origin.clone()
                };
                points.push((absolute, preference));
            }
            occupants.push(Occupant {
                conn: guest.conn,
                position,
                keep,
                rotation: command.and_then(|c| c.rotation),
                placed: guest.placed,
                dim,
                old: old.clone(),
            });
        }
        // Reserve a destination for players returning from another dimension.
        // The level change places their body once the destination is open.
        for (&conn, trip) in requested {
            if host
                .hub
                .guest(conn)
                .is_some_and(|g| g.placed && g.maxless_origin.is_none())
            {
                points.push((
                    &trip.origin + trip.position[1].floor() as i64,
                    trip.origin.clone(),
                ));
            }
        }
        // On a mounted departure the player changes dimensions before
        // the vehicle tree. Keep that exact writer and slot until the
        // destination is ready. Other players can still move and join.
        let fixed = points.len() + usize::from(direct.is_some());
        for dim in
            std::iter::once(Dim::Overworld).chain(self.levels.maxless_windows.keys().copied())
        {
            if self.vehicle_waits_in(dim)
                && let Some(frame) = self.maxless_frame(dim)
            {
                points.push((&frame.origin + 128i32, frame.origin.clone()));
            }
        }
        let plan = if let Some(plan) = direct {
            debug_assert!(points.is_empty());
            plan
        } else if points.len() == fixed {
            maxless::placement::arrange_writable(&points)
                .ok_or("No writable Maxless window covers the requested positions")?
        } else if let Some(plan) = maxless::placement::arrange_with_reservations(&points, fixed) {
            plan
        } else {
            return Ok(false);
        };
        drop(points);
        // Keep only complete, already valid assignments. A new connection,
        // portal, clamp, respawn or teleport always gets a fresh placement.
        if occupants.len() == plan.origins.len()
            && occupants.iter().all(|guest| {
                guest.keep
                    && self
                        .maxless_frame(guest.dim)
                        .is_some_and(|w| w.origin == guest.old)
            })
            && self.levels.maxless_windows.len() + 1
                == occupants
                    .iter()
                    .map(|g| &g.old)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
            && (occupants.iter().map(|g| &g.old).eq(&plan.origins)
                || (occupants.iter().all(|g| g.placed)
                    && plan.can_stay(occupants.iter().map(|g| g.position[1].floor() as i32))))
        {
            return Ok(true);
        }
        let origins = plan.origins;
        for origin in &origins {
            maxless::check_frame(origin)?;
        }
        let back = self.dim;
        // A reader which becomes the primary cursor has a new simulation
        // even when its own numeric origin did not change. Close menus in
        // the OLD level, while trades, mounts and container owners exist.
        // Promotion closes the original slot. Never promote a reserved
        // secondary. If every requested writer is reserved, the current
        // primary is disjoint and can stay parked until the transfer ends.
        let (targets, reserved) = origins.split_at(fixed);
        let promote = self
            .level
            .maxless
            .as_ref()
            .filter(|main| !origins.contains(&main.origin))
            .and_then(|_| targets.iter().find(|o| !reserved.contains(o)));
        let leaving = |guest: &Occupant, origin: &BigInt| {
            guest.placed
                && (!guest.keep
                    || guest.old != *origin
                    || (guest.dim != Dim::Overworld && promote == Some(origin)))
        };
        let mut holds = Vec::new();
        for (guest, origin) in occupants.iter().zip(&origins) {
            if guest.keep
                && leaving(guest, origin)
                && let Some(hold) = host.hub.maxless_hold(guest.conn)
            {
                holds.push(hold);
            }
        }
        if !holds.is_empty() && !self.rule_maxless_holds(&occupants, &holds) {
            return Ok(false);
        }
        let mut vehicles = std::collections::BTreeMap::new();
        let mut gliding = Vec::new();
        let mut checkpoints = std::collections::BTreeSet::new();
        let mut staying: std::collections::BTreeSet<_> = origins.iter().collect();
        let retained;
        if promote.is_none()
            && let Some(main) = self.level.maxless.as_ref()
            && !staying.contains(&main.origin)
        {
            retained = main.origin.clone();
            staying.insert(&retained);
        }
        for (guest, origin) in occupants.iter().zip(&origins) {
            if guest.keep
                && guest.old != *origin
                && let Some(g) = self.lan.as_ref().and_then(|h| h.hub.guest(guest.conn))
                && g.saved_vehicle.is_some()
                && let Some(tree) = g.saved.as_ref().and_then(|raw| raw.get("RootVehicle"))
            {
                // Don't change the old player file until the old level's
                // final save is complete. Only the nested vehicle moves.
                let mut copy = Tag::compound([("RootVehicle", tree.clone())]);
                horizon_client::maxless::storage::rebase_vehicle(&mut copy, &guest.old, origin)?;
                if let Tag::Compound(mut fields) = copy
                    && let Some(tree) = fields.remove(&"RootVehicle".into())
                {
                    vehicles.insert(guest.conn, tree);
                }
            }
            if !leaving(guest, origin) {
                continue;
            }
            // A departing player needs a checkpoint precisely when the old
            // writer also retires. A still-active window saves its inventory
            // transfers in the normal world save, with its live containers.
            if !staying.contains(&guest.old) {
                checkpoints.insert(guest.conn);
            }
            self.enter_level(guest.dim)?;
            if guest.keep && self.rockets.iter().any(|r| boosts::follows(r, guest.conn)) {
                gliding.push((guest, origin));
            }
            if !guest.keep
                && let Some(i) = self.lan.as_ref().and_then(|host| {
                    host.hub
                        .guests
                        .iter()
                        .position(|g| g.conn == guest.conn && g.sleeping)
                })
            {
                self.wake_guest(i, true, true);
                // This writer may close before another ordinary bed pass.
                self.free_left_beds();
            }
            // A pending destroy can otherwise act on identical local XYZ
            // in the newly assigned frame, long after the miner released it.
            self.guest_forget_frame_digging(guest.conn);
            self.guest_close_menus_and_tell(guest.conn);
            // Leave the vehicle in the chunk stream, never in two storage
            // owners. Only stable UUIDs and the boarding order cross a save.
            let seat = self
                .lan
                .as_ref()
                .and_then(|host| host.hub.guest(guest.conn).and_then(|g| g.vehicle));
            if let Some(seat) = seat {
                let ride = guest
                    .keep
                    .then(|| self.maxless_ride(seat, &guest.old, origin))
                    .flatten();
                if let Some(host) = self.lan.as_mut() {
                    host.hub.leave_maxless_vehicle(guest.conn, ride);
                }
            }
        }
        // Capture seats for every rider before any rocket tree leaves its
        // source. Exactly one writer must own each in-flight boost.
        let mut boosts = self.take_maxless_boosts(gliding, &staying)?;
        let targets = self.assign_maxless_windows(&origins, &occupants, promote)?;
        // The client resumes physics on receipt of the teleport. Sending it
        // while the server still waits on the player file lets a falling
        // player land and exit before the server can process the impact.
        if !checkpoints.is_empty()
            && let Some(host) = &self.lan
        {
            *departure = Some(Departure {
                players: checkpoints,
                packets: lan::CheckpointBatch::start(host.hub.guests.iter().map(|g| &g.sender)),
            });
        }
        let mut moved_beds = std::collections::HashMap::new();
        for ((guest, local), (origin, target)) in occupants
            .into_iter()
            .zip(plan.local)
            .zip(origins.into_iter().zip(targets))
        {
            let Occupant {
                conn,
                mut position,
                keep,
                rotation,
                placed,
                dim,
                old,
            } = guest;
            if let Some(tree) = vehicles.remove(&conn)
                && let Some(host) = self.lan.as_mut()
            {
                host.hub.update_guest(conn, |g| {
                    if let Some(Tag::Compound(raw)) = &mut g.saved {
                        raw.insert("RootVehicle".into(), tree);
                    }
                });
            }
            // The same physical foot block has two local coordinates.
            // Their difference is exactly old_origin - new_origin for a
            // continuous move. Both are within the validated local range.
            let delta = local - position[1].floor() as i32;
            let shift = keep.then_some(delta);
            position[1] = maxless::translated_y(position[1], delta);
            if placed && keep && origin == old && target == dim {
                continue;
            }
            if let Some(delta) = shift
                && (delta != 0 || dim != target)
                && let Some(host) = self.lan.as_mut()
            {
                host.hub.update_guest(conn, |g| {
                    if let Some(head) = &mut g.bed {
                        let before = *head;
                        head[1] = head[1].saturating_add(delta);
                        if placed {
                            moved_beds.insert((dim, before), (target, *head));
                        }
                        g.sent_bed = None;
                    }
                });
            }
            if !placed {
                if let Some((_, finder, _, spawn, _, chosen, returning)) =
                    self.pending_spawns.iter_mut().find(|p| p.0 == conn)
                {
                    align_login(
                        position,
                        old != origin || dim != target,
                        *returning,
                        finder,
                        spawn,
                        chosen,
                    );
                }
                if let Some(host) = self.lan.as_mut() {
                    host.hub.update_guest(conn, |g| {
                        g.dimension = target.id().into();
                        g.maxless_origin = Some(origin);
                        g.position = position;
                        g.previous_position = position;
                    });
                }
                continue;
            }
            self.enter_level(target)?;
            self.place_maxless_guest(
                conn,
                dim,
                Trip {
                    origin,
                    position,
                    rotation,
                },
                shift,
            )?;
            if let Some(active) = boosts.remove(&conn) {
                self.resume_maxless_boosts(conn, active)?;
            }
        }
        // Apply simultaneous slot swaps once. A vacant local coordinate
        // after a rebase can already belong to a different bed.
        for registered in &mut self.player_beds {
            if let Some(&next) = moved_beds.get(registered) {
                *registered = next;
            }
        }
        self.enter_level(if Dim::exists(back.id()) {
            back
        } else {
            Dim::Overworld
        })?;
        Ok(true)
    }

    /// Resolve both identities against the current tree. A seat that was
    /// removed or reparented must not pause its former root.
    pub(super) fn maxless_vehicle_pair(
        &self,
        seat: [i32; 4],
        root: [i32; 4],
    ) -> Option<(u32, u32)> {
        let id = self.vehicle_by_uuid(seat)?;
        let found = self.entity_root_vehicle(self.entity(id)?)?;
        (lan::playerdata::uuid_ints(self.entity_known_uuid(found)?) == root)
            .then_some((id, found.id()))
    }

    /// A frame handoff detaches riders until their new columns and teleport
    /// are acknowledged. Keep the original vehicle from wandering away
    /// during that gap. A rider already back in control takes precedence.
    pub(super) fn pending_maxless_vehicle(&self, guest: &lan::guest::Guest) -> Option<u32> {
        let root = guest.maxless_vehicle_root?;
        if !guest.placed
            || guest.vehicle.is_some()
            || guest.dead
            || guest.health <= 0.0
            || guest.dimension != self.dim.id()
            || guest.maxless_origin.as_ref()? != &self.maxless_frame(self.dim)?.origin
        {
            return None;
        }
        let (_, id) = self.maxless_vehicle_pair(guest.saved_vehicle?, root)?;
        (self.riding != Some(id) && !self.ridden_by_guest(id)).then_some(id)
    }

    /// Capture a direct seat, not a runtime network ID. A vehicle that has
    /// already left the destination's simulation cannot safely be reattached.
    fn maxless_ride(
        &mut self,
        seat: u32,
        old: &BigInt,
        next: &BigInt,
    ) -> Option<([i32; 4], [i32; 4])> {
        let root = self.entity_root_vehicle(self.entity(seat)?)?;
        let [_, y, _] = self.entity_position(root)?;
        let shift = i32::try_from(old - next).ok()?;
        if !maxless::covers(maxless::translated_y(y, shift)) {
            return None;
        }
        Some((self.uuid_for(seat), self.uuid_for(root.id())))
    }

    /// Keep unchanged windows, retire all other secondary writers before
    /// opening any overlapping reader, then publish new simulation slots. A
    /// slot's interned name depends on the concurrent load, never the altitude.
    fn assign_maxless_windows(
        &mut self,
        origins: &[BigInt],
        occupants: &[Occupant],
        promote: Option<&BigInt>,
    ) -> Result<Vec<Dim>> {
        // Borrow the input addresses while assigning their slots, then
        // return just the slot indices. A key can be a full MiB.
        let mut assigned = std::collections::BTreeMap::new();
        let main = self
            .level
            .maxless
            .as_ref()
            .ok_or("Missing Maxless settings")?;
        let primary = promote.unwrap_or(&main.origin);
        if let Some(origin) = origins.iter().find(|&origin| origin == primary) {
            assigned.insert(origin, Dim::Overworld);
        }
        let mut close = Vec::new();
        for (&dim, window) in &self.levels.maxless_windows {
            if &window.origin != primary
                && let Some(origin) = origins.iter().find(|&origin| origin == &window.origin)
            {
                assigned.insert(origin, dim);
            } else {
                close.push(dim);
            }
        }
        // This applies to a shared primary moving as one group too. A
        // delayed position packet must never let its previous readers
        // publish disk samples of newly writable sections.
        if promote.is_some()
            || !close.is_empty()
            || origins.iter().any(|o| !assigned.contains_key(o))
        {
            self.levels.maxless_view_scope = Arc::new(());
        }
        self.enter_level(Dim::Overworld)?;
        for dim in close {
            if self.levels.parked.contains_key(&dim) {
                self.close_parked_level(dim)?;
            }
            self.levels.maxless_windows.remove(&dim);
            self.spawn_wait.retain(|(level, _)| *level != dim);
            if let Some(host) = self.lan.as_mut() {
                host.mob_state.remove(&dim);
            }
            unregister_slot(dim);
        }
        if let Some(primary) = promote {
            let centers: Vec<_> = occupants
                .iter()
                .zip(origins)
                .filter(|(guest, origin)| {
                    guest.placed && guest.dim == Dim::Overworld && *origin == primary
                })
                .map(|(guest, _)| {
                    (
                        (guest.position[0].floor() as i32) >> 4,
                        (guest.position[2].floor() as i32) >> 4,
                    )
                })
                .collect();
            self.replace_maxless_window(primary, &centers)?;
        }
        let overworld = DimensionFacts::of_level(horizon_core::LevelKey::OVERWORLD);
        let mut slot = 0usize;
        let mut targets = Vec::with_capacity(origins.len());
        for origin in origins {
            if let Some(&dim) = assigned.get(origin) {
                targets.push(dim);
                continue;
            }
            let id = loop {
                slot += 1;
                let name = format!("{}{slot}", maxless::SLOT_PREFIX);
                if !Dim::exists(&name) && !self.level_shapes.has(&name) {
                    break name;
                }
            };
            let frame = self
                .level
                .maxless
                .as_ref()
                .ok_or("Missing Maxless settings")?
                .with_origin(origin);
            let dim = register_slot(&id, overworld)?;
            self.levels.maxless_windows.insert(dim, frame);
            if let Err(why) = self.enter_level(dim) {
                self.levels.maxless_windows.remove(&dim);
                unregister_slot(dim);
                return Err(why);
            }
            assigned.insert(origin, dim);
            targets.push(dim);
        }
        self.retarget_maxless_pearls();
        Ok(targets)
    }

    /// Prefer each player's feet before increasingly distant rings. Cap the
    /// search independently of the horizontal view distance. The store still
    /// supplies edited layers before these generated sections are considered.
    fn nearby_maxless_sections(
        &self,
        centers: &[(i32, i32)],
    ) -> Vec<&Arc<horizon_client::chunk::Chunk>> {
        use maxless::terrain::Handoff;
        let capacity = self.world.chunks.len().min(Handoff::MAX_COLUMNS);
        let mut selected = Vec::with_capacity(capacity);
        let mut seen = std::collections::HashSet::new();
        'rings: for radius in 0..=Handoff::RADIUS {
            for &(cx, cz) in centers {
                for dz in -radius..=radius {
                    // Traverse each perimeter once. Only multiple players'
                    // rings can ask for the same column twice.
                    let step = if dz.abs() == radius { 1 } else { 2 * radius };
                    for dx in (-radius..=radius).step_by(step as usize) {
                        let key = (cx + dx, cz + dz);
                        if let Some(chunk) = self.world.chunks.get(&key)
                            && chunk.lit
                            && (centers.len() == 1 || seen.insert(key))
                        {
                            selected.push(chunk);
                            if selected.len() == capacity {
                                break 'rings;
                            }
                        }
                    }
                }
            }
        }
        selected
    }

    fn replace_maxless_window(&mut self, origin: &BigInt, centers: &[(i32, i32)]) -> Result<()> {
        let next = self
            .level
            .maxless
            .as_ref()
            .ok_or("Missing Maxless settings")?
            .with_origin(origin);
        let started = std::time::Instant::now();
        // Finish pending writes, including entities and scheduled ticks, before
        // the next set of workers can read the overlapping slabs.
        self.native_chunks_loaded();
        self.save_level_pass_inner(true, true, true, true, true)?;
        self.save.check_storage()?;
        if !self.save.failed_chunk_writes().is_empty() {
            return Err("Cannot shift Maxless terrain with unsaved chunks".into());
        }
        let elapsed_ms = || started.elapsed().as_secs_f64() * 1000.0;
        let saved = elapsed_ms();
        // Test the exact signed gap and the sky phase before enumerating
        // any chunks. No overlap work on a jump or a stretch of empty sky.
        let handoff = self.level.maxless.as_ref().and_then(|old| {
            let columns = std::iter::once_with(|| self.nearby_maxless_sections(centers)).flatten();
            maxless::terrain::Handoff::capture(old, &next, columns)
        });
        let reused = handoff.as_ref().map_or(0, |cache| cache.columns());
        let captured = elapsed_ms();
        let mut fresh = self.open_level_in_frame(Dim::Overworld, Some(&next), handoff)?;
        let opened = elapsed_ms();
        // Reuse the unload notification list to keep the column buffers
        // alive until a worker can release them. No extra snapshots.
        let columns: Vec<_> = self.world.chunks.values().cloned().collect();
        let column_count = columns.len();
        self.native_chunks_unloaded(&columns);
        let notified = elapsed_ms();
        for id in self.persist.uuids.keys() {
            self.entity_attachments.remove(id);
        }
        fresh.world.game_time = self.world.game_time;
        fresh.world.day_time = self.world.day_time;
        fresh.world.end_clock = self.world.end_clock;
        fresh.world.weather = self.world.weather;
        fresh.world.health_rules = self.world.health_rules;
        fresh.world.watched = std::mem::take(&mut self.world.watched);
        self.remember_retiring_sky();
        // The primary owns the logical Overworld's last sleep announcement.
        let sleep_seen = self.sleep_seen;
        if let Some(store) = self.save.maxless_store() {
            self.levels
                .maxless_events
                .park(store, &mut self.block_ticks);
        }
        self.swap_level(&mut fresh);
        self.sleep_seen = sleep_seen;
        let swapped = elapsed_ms();
        // This replaces the data of an already-open dimension. There is no
        // LevelEvent.Load to bind the new lists. Retire the old producers
        // before publishing UUIDs for the arriving entities and their riders.
        // Stop work on the outgoing mailbox here. The new streamer owns
        // the wait for readers and the last batch of column references.
        let (world_done, stream_done) = {
            let old = fresh;
            drop(old.world);
            let world_done = elapsed_ms();
            old.streaming
                .retire_for_window(&mut self.streaming, columns);
            (world_done, elapsed_ms())
        };
        let retired = elapsed_ms();
        let journal = self.resident_entities.table.borrow().producer();
        self.bind_resident_owners(&journal, self.dim.key(), true);
        self.level.maxless = Some(next);
        self.sync_maxless_command_y();
        if let Some(host) = &mut self.lan {
            host.states = Default::default();
            host.mob_state.remove(&Dim::Overworld);
            host.border_sent = None;
        }
        self.apply_settings();
        self.read_raids();
        self.sync_hub_clocks();
        let total = elapsed_ms();
        log::info!(
            "Maxless: frame origin {} after {} columns in {total:.2} ms ({reused} overlapping columns retained, save {saved:.2}, capture {:.2}, open {:.2}, retire {:.2}, resume {:.2} ms) [notify {:.2}, swap {:.2}, drop {:.2}] [world {:.2}, stream {:.2}, rest {:.2}]",
            maxless::compact::log_y(origin),
            column_count,
            captured - saved,
            opened - captured,
            retired - opened,
            total - retired,
            notified - opened,
            swapped - notified,
            retired - swapped,
            world_done - swapped,
            stream_done - world_done,
            retired - stream_done,
        );
        Ok(())
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn a_private_frame_shares_its_type_until_clear_or_server_drop() {
        use crate::game::{levels::Levels, world_loading::dimension_facts_test_lock};
        let _guard = dimension_facts_test_lock();
        let mut facts = DimensionFacts::overworld().clone();
        facts.height.min_y = maxless::SHAPE.min_y;
        facts.height.height = maxless::SHAPE.height;
        facts.height.logical_height = maxless::SHAPE.logical_height;
        let facts: &'static DimensionFacts = Box::leak(Box::new(facts));
        let id = "maxless:frame/4000000001";
        let key = horizon_core::LevelKey::parse(id).unwrap();
        for explicit in [true, false] {
            let mut levels = Levels::default();
            let dim = register_slot(id, facts).unwrap();
            levels
                .maxless_windows
                .insert(dim, Window::new(Default::default()).unwrap());
            assert!(std::ptr::eq(DimensionFacts::of_level(key), facts));
            if explicit {
                levels.clear();
            }
            drop(levels);
            assert!(!Dim::exists(id));
            assert!(std::ptr::eq(
                DimensionFacts::of_level(key),
                DimensionFacts::overworld()
            ));
        }
    }

    #[test]
    fn maxless_far_samples_follow_the_exact_viewer_after_slot_reuse() {
        let slot = Dim::Extra(mod_api::__private::dimension_key("maxless:frame/1"));
        let a = BigInt::from(1) << 3333usize;
        let b = -&a;
        let shifted = &b + 16i32;
        let here = Dim::Overworld;
        let slots = [(here, &a), (slot, &b)];
        assert_eq!(viewer_level(here, None, slots.into_iter()), None);
        assert_eq!(viewer_level(here, Some(&a), slots.into_iter()), Some(here));
        assert_eq!(viewer_level(here, Some(&b), slots.into_iter()), Some(slot));
        assert_eq!(
            viewer_level(Dim::End, None, slots.into_iter()),
            Some(Dim::End)
        );
        assert_eq!(viewer_level(Dim::End, Some(&b), slots.into_iter()), None);
        let after = [(here, &a), (slot, &shifted)];
        assert_eq!(viewer_level(here, Some(&b), after.into_iter()), None);
        assert_eq!(
            viewer_level(here, Some(&shifted), after.into_iter()),
            Some(slot)
        );
        assert_eq!(viewer_level(here, None, std::iter::empty()), Some(here));
    }

    #[test]
    fn spawn_projection_resolves_only_covering_windows_at_both_extremes() {
        let slot = Dim::Extra(mod_api::__private::dimension_key("maxless:frame/1"));
        let high = BigInt::from(1) << 330usize;
        let low = -&high;
        let windows = [(Dim::Overworld, &high), (slot, &low)];
        // The saved point is two strides below a different active window.
        let saved = &low - 256;
        assert_eq!(projection(&saved, 64.0, windows), Some((slot, -256)));
        assert_eq!(projection(&saved, 63.999, windows), None);
        assert_eq!(
            projection(&high, 447.999, windows),
            Some((Dim::Overworld, 0))
        );
        assert_eq!(projection(&high, 448.0, windows), None);
        assert_eq!(projection(&high, f64::NAN, windows), None);
    }

    #[test]
    fn missing_bed_reserves_world_spawn_before_searching_for_a_column() {
        let primary = BigInt::from(-100_000_000);
        let spawn = BigInt::default();
        // The offset fits i32, but a column search in that window would
        // start a hundred million blocks above the native level.
        assert_eq!(projection(&spawn, 80.0, [(Dim::Overworld, &primary)]), None);
        let origins = maxless::placement::arrange(&[
            (&primary + 100, primary.clone()),
            (BigInt::from(80), spawn.clone()),
        ])
        .origins;
        let slot = Dim::Extra(mod_api::__private::dimension_key("maxless:frame/2"));
        let windows = [(Dim::Overworld, &origins[0]), (slot, &origins[1])];
        assert_eq!(projection(&spawn, 80.0, windows), Some((slot, 0)));
    }

    #[test]
    fn first_login_restarts_a_stale_search_but_reconnect_keeps_exact_feet() {
        let mut finder = Some(horizon_client::world_spawn::PlayerSpawnFinder::new(
            [0, 75, 0],
            1,
            |_| 0,
        ));
        let mut spawn = [0.5, 75.0, 0.5];
        let mut chosen = Some([1.5, 76.0, 0.5]);
        let shifted = [0.5, 203.0, 0.5];
        align_login(shifted, true, false, &mut finder, &mut spawn, &mut chosen);
        assert_eq!(spawn, shifted);
        assert!(finder.is_none() && chosen.is_none());

        let safe = [2.5, 204.0, 0.5];
        chosen = Some(safe);
        align_login(shifted, false, false, &mut finder, &mut spawn, &mut chosen);
        assert_eq!(chosen, Some(safe));

        let feet = [10.125, 107.75, -2.375];
        align_login(feet, true, true, &mut finder, &mut spawn, &mut chosen);
        assert_eq!(chosen, Some(feet));
    }
}
