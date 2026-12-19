//! The Maxless Overworld. The level tick is the only owner that can publish
//! a different frame. Every streaming worker and writer has an immutable one.
use super::{Dim, Game, Level, Options, Result};
use horizon_client::{
    maxless::{self, BigInt, Window},
    save,
};
use horizon_core::{geometry::Vec3, nbt::Tag};
use std::path::Path;

pub(super) fn prepare(root: &Path, level: &mut Level, created: bool, options: &Options) -> Result<()> {
    let stored = root.join("maxless").try_exists()?;
    if created {
        if stored || root.join("level.dat").try_exists()? {
            // A missing settings record must never install a new seed over an old store.
            if stored || options.maxless.is_some() {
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
        if stored || options.maxless.is_some() {
            return Err("Maxless requires a new world. Choose a new world name to keep this save intact.".into());
        }
        return Ok(());
    };
    if !stored || !root.join("maxless/terrain.sqlite3").is_file() || save::is_native_world(root) {
        return Err("Maxless terrain is missing. Restore the complete world from backup.".into());
    }
    let header = save::read_current_level_dat(root).ok_or("Missing Maxless level data")?;
    let data = header.get("Data").ok_or("Missing Maxless metadata")?;
    let series = save::text(data.get("Version").and_then(|tag| tag.get("Series")));
    let seed = save::world_gen_settings(root).as_ref().and_then(save::world_gen_seed);
    if series.as_deref() != Some(maxless::SERIES)
        || seed.is_none()
        || seed.map(Tag::Long).as_ref() != data.get("MaxlessSeed")
    {
        return Err("Maxless version or seed mismatch. Restore the complete world from backup.".into());
    }
    if options.test_terrain || options.maxless.as_ref().is_some_and(|s| s != &frame.settings && *s != maxless::Settings::default()) {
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

impl Game<'_> {
    pub(super) fn maxless_respawn_needed(&self, conn: u32) -> Option<BigInt> {
        let frame = self.level.maxless.as_ref()?;
        let host = self.lan.as_ref()?;
        let guest = host.hub.guest(conn)?;
        if !guest.dead || !guest.placed_in(Dim::Overworld.id())
            || guest.respawn_elsewhere.as_ref().is_some_and(|p| p.0 != Dim::Overworld.id())
            || host.hub.guests.iter().any(|g| g.conn != conn && g.placed_in(Dim::Overworld.id())) {
            return None;
        }
        let personal = guest.spawn.is_some() || guest.respawn_elsewhere.is_some();
        let to = guest.maxless_respawn_origin.as_ref().filter(|_| personal).unwrap_or(&frame.spawn_origin);
        (to != &frame.origin).then(|| to.clone())
    }

    fn maxless_revive(&mut self, conn: u32) -> Result<()> {
        if let Some(origin) = self.maxless_respawn_needed(conn) {
            self.enter_level(Dim::Overworld)?;
            self.replace_maxless_window(&origin)?;
            let world_spawn = self.world_spawn_position();
            if let Some(host) = &mut self.lan {
                let slot = host.hub.guests.iter().position(|g| g.conn == conn);
                if let Some(i) = slot {
                    let g = &host.hub.guests[i];
                    let at = g.spawn.or_else(|| g.respawn_elsewhere.as_ref().map(|p| [
                        f64::from(p.1[0])+0.5, f64::from(p.1[1]), f64::from(p.1[2])+0.5,
                    ])).unwrap_or(world_spawn);
                    host.hub.update_guest(conn, |g| g.maxless_origin = Some(origin.clone()));
                    host.hub.maxless_shift(i, at, &origin.to_string(), false);
                }
            }
        }
        self.guest_respawn(conn);
        Ok(())
    }

    pub(super) fn tick_maxless(&mut self) -> Result<()> {
        if let Some(conn) = self.levels.maxless_respawn.take() {
            self.maxless_revive(conn)?;
        }
        // Respawn to a different dimension discards the client frame.
        if let Some(frame) = self.level.maxless.as_ref()
            && let Some(host) = self.lan.as_mut() {
            for i in 0..host.hub.guests.len() {
                let g = &host.hub.guests[i];
                if !g.placed { continue; }
                if g.placed_in(Dim::Overworld.id()) && g.maxless_origin.is_none() {
                    host.hub.update_guest(g.conn, |g| g.maxless_origin = Some(frame.origin.clone()));
                    host.hub.maxless_origin(i, &frame.origin.to_string());
                } else if g.dimension != Dim::Overworld.id() && g.maxless_origin.is_some() {
                    host.hub.update_guest(g.conn, |g| g.maxless_origin = None);
                }
            }
        }
        let Some(host) = &self.lan else { return Ok(()) };
        let Some(window) = self.level.maxless.as_ref() else { return Ok(()) };
        let overworld = Dim::Overworld.id();
        let requested = self.levels.maxless_trip.take().filter(|trip| {
            host.hub.guest(trip.conn).is_some_and(|g| g.placed_in(overworld))
        });
        let keep_motion = requested.is_none();
        let Some(trip) = requested.or_else(|| {
            host.hub.guests.iter().find_map(|g| {
                if !g.placed_in(overworld) || g.health <= 0.0 || !g.client_loaded()
                    || self.on_server_trip(g.conn) {
                    return None;
                }
                let [x, y, z] = g.position;
                let (origin, local) = window.recenter(y)?;
                // Do not bounce two people back and forth if they straddle
                // the preferred band but both fit inside the current one.
                if (-32.0..288.0).contains(&y) {
                    let dy = i32::try_from(&window.origin - &origin).ok()?;
                    if host.hub.guests.iter().any(|other| {
                        other.conn != g.conn && other.placed_in(overworld)
                            && !(32.0..224.0).contains(&(other.position[1] + f64::from(dy)))
                    }) { return None; }
                }
                Some(Trip { conn: g.conn, origin, position: [x, local, z], rotation: None })
            })
        }) else { return Ok(()) };
        let moved = window.origin != trip.origin;
        let mut arrival = Vec::new();
        for (i,g) in host.hub.guests.iter().enumerate() {
            if !g.placed_in(overworld) { continue }
            if g.conn == trip.conn {
                arrival.push((i, g.conn, trip.position, keep_motion));
            } else if moved {
                let [x,y,z] = g.position;
                // Nearby players keep their *global* position and motion.
                let delta = i32::try_from(&window.origin - &trip.origin).ok();
                let Some(local_y) = delta.map(|d| y + f64::from(d)).filter(|v| (-32.0..288.0).contains(v)) else {
                    return Ok(());
                };
                arrival.push((i, g.conn, [x,local_y,z], true));
            }
        }
        let back = self.dim;
        self.enter_level(Dim::Overworld)?;
        if moved {
            self.replace_maxless_window(&trip.origin)?;
        }
        let decimal = trip.origin.to_string();
        for (i, conn, position, keep) in arrival {
            if let Some(host) = &mut self.lan {
                host.hub.update_guest(conn, |g| {
                    g.maxless_origin = Some(trip.origin.clone());
                    if conn == trip.conn && let Some([yaw,pitch]) = trip.rotation {
                        g.yaw = yaw;
                        g.head_yaw = yaw;
                        g.pitch = pitch;
                    }
                });
                host.hub.maxless_shift(i, position, &decimal, keep);
            }
            let [x, y, z] = position;
            self.hold_for_chunks(conn, Vec3::new(x, y, z));
        }
        if back != self.dim { self.enter_level(back)?; }
        Ok(())
    }

    fn replace_maxless_window(&mut self, origin: &BigInt) -> Result<()> {
        let mut next = self.level.maxless.clone().ok_or("Missing Maxless settings")?;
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
        log::info!("Maxless: frame origin {} after {} columns in {:.2} ms", origin, chunks.len(), started.elapsed().as_secs_f64() * 1000.);
        Ok(())
    }
}
