//! The Maxless Overworld. The level tick is the only owner that can publish
//! a different frame. Every streaming worker and writer has an immutable one.
use super::{Dim, Game, Level, Options, Result};
use horizon_client::{
    maxless::{self, BigInt, Window},
    save,
};
use horizon_core::{geometry::Vec3, nbt::Tag};
use std::path::Path;

/// Refuse a change of storage type before any legacy migration, data fixer
/// or fallback of level.dat can modify a pre-existing world.
pub(super) fn preflight(root: &Path, requested: bool) -> Result<()> {
    if requested && !root.join("maxless/terrain.sqlite3").is_file() {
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

pub(super) struct Trip {
    pub(super) conn: u32,
    pub(super) origin: BigInt,
    pub(super) position: [f64; 3],
    pub(super) rotation: Option<[f32; 2]>,
}

struct Occupant {
    conn: u32,
    position: [f64; 3],
    fraction: f64,
    keep: bool,
    rotation: Option<[f32; 2]>,
    placed: bool,
    dim: Dim,
    old: BigInt,
}

impl Game<'_> {
    fn maxless_respawn_trip(&self, conn: u32) -> Option<Trip> {
        let frame = self.level.maxless.as_ref()?;
        let guest = self.lan.as_ref()?.hub.guest(conn)?;
        if !guest.dead || guest.maxless_origin.is_none() {
            return None;
        }
        let personal = guest.spawn.is_some() || guest.respawn_elsewhere.is_some();
        let position = if let Some(saved) = &guest.respawn_elsewhere {
            if saved.0 != Dim::Overworld.id() && !maxless::slot_name(&saved.0) {
                return None;
            }
            let [x, y, z] = saved.1;
            [f64::from(x) + 0.5, f64::from(y), f64::from(z) + 0.5]
        } else {
            guest.spawn.unwrap_or_else(|| self.world_spawn_position())
        };
        let origin = guest
            .maxless_respawn_origin
            .as_ref()
            .filter(|_| personal)
            .unwrap_or(&frame.spawn_origin)
            .clone();
        Some(Trip {
            conn,
            origin,
            position,
            rotation: None,
        })
    }

    pub(super) fn maxless_respawn_needed(&self, conn: u32) -> bool {
        let Some(target) = self.maxless_respawn_trip(conn) else {
            return false;
        };
        let Some(g) = self.lan.as_ref().and_then(|host| host.hub.guest(conn)) else {
            return false;
        };
        let Some(origin) = g.maxless_origin.as_ref() else {
            return false;
        };
        i32::try_from(target.origin - origin).map_or(true, |d| {
            !(-64.0..320.0).contains(&(target.position[1] + f64::from(d)))
        })
    }

    /// Saved spawn coordinates are local to the origin paired with them, not
    /// necessarily local to the slot selected for the respawning player.
    pub(super) fn maxless_spawn_projection(&self, conn: u32, world: bool) -> Option<(Dim, i32)> {
        let guest = self.lan.as_ref()?.hub.guest(conn)?;
        let dim = Dim::from_name(guest.dimension);
        let frame = self.maxless_frame(dim)?;
        let origin = if world {
            self.level.maxless.as_ref()?.spawn_origin.clone()
        } else {
            self.maxless_respawn_trip(conn)?.origin
        };
        Some((dim, i32::try_from(origin - &frame.origin).ok()?))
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
            if !guest.placed {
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
                    host.hub.maxless_origin(i, &window.origin.to_string());
                }
                (None, Some(_)) => {
                    host.hub.update_guest(conn, |g| g.maxless_origin = None);
                }
                _ => {}
            }
        }
    }

    pub(super) fn tick_maxless(&mut self) -> Result<()> {
        self.refresh_maxless_guests();
        let revive = self.levels.maxless_respawn.take();
        let mut trip = self.levels.maxless_trip.take();
        if let Some(conn) = revive {
            if let Some(destination) = self.maxless_respawn_trip(conn) {
                self.place_maxless(Some(destination))?;
            }
            if let Some(guest) = self.lan.as_ref().and_then(|h| h.hub.guest(conn)) {
                let dim = Dim::from_name(guest.dimension);
                self.enter_level(dim)?;
            }
            self.guest_respawn(conn);
        }
        let Some(host) = &self.lan else { return Ok(()) };
        trip = trip.filter(|request| {
            host.hub
                .guest(request.conn)
                .is_some_and(|g| g.placed && g.maxless_origin.is_some())
        });
        // No world-coordinate arithmetic, allocation or storage access on an
        // ordinary interior tick. The queue also covers a returning player who
        // logged out in a different window from the host.
        let needs = trip.is_some()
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
                    && (!(32.0..224.0).contains(&g.position[1])
                        || frame.clamped_y(g.position[1]).is_some())
            })
            || self
                .levels
                .maxless_windows
                .keys()
                .any(|dim| !host.hub.guests.iter().any(|g| g.dimension == dim.id()));
        if needs {
            self.place_maxless(trip)?;
        }
        Ok(())
    }

    /// Select all destinations before transferring a writer. Pending logins
    /// participate in the same plan, preventing a stale player.dat from being
    /// decoded against another guest's altitude.
    fn place_maxless(&mut self, requested: Option<Trip>) -> Result<()> {
        let Some(host) = &self.lan else { return Ok(()) };
        let mut occupants = Vec::new();
        let mut points = Vec::new();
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
            let command = requested.as_ref().filter(|t| t.conn == guest.conn);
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
            let absolute = origin + ground as i64;
            let preference = if command.is_none() && guest.placed {
                frame
                    .recenter(y)
                    .map_or_else(|| origin.clone(), |(base, _)| base)
            } else {
                origin.clone()
            };
            points.push((absolute, preference));
            occupants.push(Occupant {
                conn: guest.conn,
                position,
                fraction: y - ground,
                keep,
                rotation: command.and_then(|c| c.rotation),
                placed: guest.placed,
                dim,
                old: old.clone(),
            });
        }
        let origins = maxless::placement::arrange(&points);
        if occupants.iter().zip(&origins).all(|(guest, origin)| {
            guest.keep
                && &guest.old == origin
                && self
                    .maxless_frame(guest.dim)
                    .is_some_and(|w| &w.origin == origin)
        }) && self.levels.maxless_windows.len() + 1
            == origins
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        {
            return Ok(());
        }
        let back = self.dim;
        let assignments = self.assign_maxless_windows(&origins)?;
        for ((guest, (y, _)), origin) in occupants.into_iter().zip(points).zip(origins) {
            let Occupant {
                conn,
                mut position,
                fraction,
                keep,
                rotation,
                placed,
                dim,
                old,
            } = guest;
            let target = assignments[&origin];
            position[1] = f64::from(i32::try_from(y - &origin)?) + fraction;
            if !placed {
                if let Some(host) = self.lan.as_mut() {
                    host.hub.update_guest(conn, |g| {
                        g.dimension = target.id().into();
                        g.maxless_origin = Some(origin);
                        g.position = position;
                        g.previous_position = position;
                    });
                }
                if let Some(pending) = self.pending_spawns.iter_mut().find(|p| p.0 == conn) {
                    pending.5 = Some(position);
                }
                continue;
            }
            if keep && origin == old && target == dim {
                continue;
            }
            self.enter_level(target)?;
            let Some(host) = self.lan.as_mut() else {
                continue;
            };
            let index = host.hub.guests.iter().position(|g| g.conn == conn);
            let Some(i) = index else { continue };
            host.hub.update_guest(conn, |g| {
                g.maxless_origin = Some(origin.clone());
                if let Some([yaw, pitch]) = rotation {
                    g.yaw = yaw;
                    g.head_yaw = yaw;
                    g.pitch = pitch;
                }
            });
            host.hub
                .maxless_shift(i, position, &origin.to_string(), keep);
            self.hold_for_chunks(conn, Vec3::new(position[0], position[1], position[2]));
        }
        self.enter_level(if Dim::exists(back.id()) {
            back
        } else {
            Dim::Overworld
        })?;
        Ok(())
    }

    /// Keep unchanged windows, retire all other secondary writers before
    /// opening any overlapping reader, then publish new simulation slots. A
    /// slot's interned name depends on the concurrent load, never the altitude.
    fn assign_maxless_windows(
        &mut self,
        origins: &[BigInt],
    ) -> Result<std::collections::BTreeMap<BigInt, Dim>> {
        let mut assigned = std::collections::BTreeMap::new();
        let Some(main) = &self.level.maxless else {
            return Ok(assigned);
        };
        let primary = if origins.contains(&main.origin) || origins.is_empty() {
            main.origin.clone()
        } else {
            origins[0].clone()
        };
        assigned.insert(primary.clone(), Dim::Overworld);
        let mut close = Vec::new();
        for (&dim, window) in &self.levels.maxless_windows {
            if window.origin != primary && origins.contains(&window.origin) {
                assigned.insert(window.origin.clone(), dim);
            } else {
                close.push(dim);
            }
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
            Dim::remove_extra(dim.id());
        }
        if self
            .level
            .maxless
            .as_ref()
            .is_some_and(|f| f.origin != primary)
        {
            self.replace_maxless_window(&primary)?;
        }
        let mut slot = 0usize;
        for origin in origins {
            if assigned.contains_key(origin) {
                continue;
            }
            let id = loop {
                slot += 1;
                let name = format!("{}{slot}", maxless::SLOT_PREFIX);
                if !Dim::exists(&name) && !self.level_shapes.has(&name) {
                    break name;
                }
            };
            Dim::add_extra(&id);
            let dim = Dim::extra(&id).ok_or("Maxless slot registration failed")?;
            let mut frame = self
                .level
                .maxless
                .clone()
                .ok_or("Missing Maxless settings")?;
            frame.origin.clone_from(origin);
            self.levels.maxless_windows.insert(dim, frame);
            if let Err(why) = self.enter_level(dim) {
                self.levels.maxless_windows.remove(&dim);
                Dim::remove_extra(dim.id());
                return Err(why);
            }
            assigned.insert(origin.clone(), dim);
        }
        Ok(assigned)
    }

    fn replace_maxless_window(&mut self, origin: &BigInt) -> Result<()> {
        let mut next = self
            .level
            .maxless
            .clone()
            .ok_or("Missing Maxless settings")?;
        next.origin.clone_from(origin);
        let started = std::time::Instant::now();
        // Finish pending writes, including entities and scheduled ticks, before
        // the next set of workers can read the overlapping slabs.
        self.native_chunks_loaded();
        self.save_level_pass_inner(true, true, true, true, true)?;
        self.save.check_storage()?;
        if !self.save.failed_chunk_writes().is_empty() {
            return Err("Cannot shift Maxless terrain with unsaved chunks".into());
        }
        let mut fresh = self.open_level_in_frame(Dim::Overworld, Some(&next))?;
        let chunks: Vec<_> = self.world.chunks.values().cloned().collect();
        self.native_chunks_unloaded(&chunks);
        for id in self.persist.uuids.keys() {
            self.entity_attachments.remove(id);
        }
        fresh.world.game_time = self.world.game_time;
        fresh.world.day_time = self.world.day_time;
        fresh.world.end_clock = self.world.end_clock;
        fresh.world.weather = self.world.weather;
        fresh.world.health_rules = self.world.health_rules;
        fresh.world.watched = std::mem::take(&mut self.world.watched);
        self.swap_level(&mut fresh);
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
        drop(fresh);
        log::info!(
            "Maxless: frame origin {} after {} columns in {:.2} ms",
            origin,
            chunks.len(),
            started.elapsed().as_secs_f64() * 1000.
        );
        Ok(())
    }
}
