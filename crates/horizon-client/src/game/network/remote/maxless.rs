//! The server sends an origin marker immediately before an ordinary absolute
//! teleport. Keep the old world usable until the teleport arrives, then move the
//! collision scene and the player in one ordered packet turn.
use super::{Chunk, Game, Result, Vec3, play};
use horizon_client::{
    chunk::{Light, Section, sky_frame::SkyFrame},
    lan::hub::maxless::{Change, Marker, decode, decode_death},
    maxless::{ADDRESS_BYTES, BigInt, SLAB_HEIGHT, STRIDE, compact::Projection, position_y},
    section_mask::SectionMask,
};
use std::sync::{Arc, Weak};

/// The server keeps a client-driven mount's position but deliberately
/// zeroes its movement. Keep the client's last step across that one gap.
struct DrivenStep {
    uuid: [i32; 4],
    species: horizon_client::mobs::Species,
    position: Vec3,
    velocity: Vec3,
}

#[derive(Default)]
pub(super) struct Remount {
    wait: u8,
    step: Option<DrivenStep>,
}

/// At most one held item can be predicted. Its sequence survives an origin
/// change, unlike local block positions, and ends at the normal block ack.
#[derive(Default)]
pub(super) struct UsePrediction(Option<(i32, usize)>);

impl UsePrediction {
    pub(super) fn started(&mut self, before: i32, sequence: i32, using: Option<(usize, u32)>) {
        self.0 = using
            .filter(|_| sequence > before)
            .map(|(slot, _)| (sequence, slot));
    }

    pub(super) fn acknowledge(&mut self, through: i32) {
        self.0 = self.0.filter(|(sequence, _)| *sequence > through);
    }

    fn reject(&mut self, data: &[u8], using: &mut Option<(usize, u32)>) -> bool {
        let Some(sequence) =
            horizon_protocol::packets::custom_payload::maxless_rejected_use_sequence(data)
        else {
            return false;
        };
        let Some((_, slot)) = self.0.take_if(|(pending, _)| *pending == sequence) else {
            return false;
        };
        using.take_if(|(current, _)| *current == slot).is_some()
    }
}

/// Vanilla SpawnInfo always wins. When its marker was absent, only the
/// first Join can introduce the optional owner-only supplement. Close that
/// opportunity at the end of that message or on an unrelated packet.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Recovery {
    #[default]
    Closed,
    Spawned,
    Joined(i32),
}

impl Recovery {
    pub(super) fn spawn(spawn: &play::SpawnInfo) -> Self {
        if spawn.dimension == "minecraft:overworld" && spawn.last_death.is_none() {
            Self::Spawned
        } else {
            Self::Closed
        }
    }

    fn origin(&mut self, change: Change, id: i32) {
        *self = if *self == Self::Spawned && matches!(change, Change::Join(_)) {
            Self::Joined(id)
        } else {
            Self::Closed
        };
    }
}

impl super::Remote {
    /// Authoritative snapshots must be contiguous. A death hint may be
    /// dropped independently, but cannot be resumed after another packet.
    pub(super) fn before_maxless_packet(&mut self, packet: &play::Clientbound) -> Result<()> {
        use horizon_protocol::packets::custom_payload::{
            MAXLESS_DEATH_CHANNEL, MAXLESS_ORIGIN_CHANNEL,
        };
        if let Some(marker) = &self.maxless_pending
            && !matches!(packet, play::Clientbound::PlayerPosition(p) if p.teleport == marker.id)
        {
            return Err("Expected matching Maxless teleport".into());
        }
        if self.maxless_parts.channel().is_none()
            && !matches!(self.maxless_recovery, Recovery::Joined(_))
        {
            return Ok(());
        }
        let payload = match packet {
            play::Clientbound::CustomPayload(p) => p.channel.as_str(),
            _ => "",
        };
        if payload != MAXLESS_DEATH_CHANNEL && matches!(self.maxless_recovery, Recovery::Joined(_))
        {
            self.maxless_recovery = Recovery::Closed;
        }
        match self.maxless_parts.channel() {
            Some(false) if payload != MAXLESS_ORIGIN_CHANNEL => {
                return Err("Interrupted Maxless origin".into());
            }
            Some(true) if payload != MAXLESS_DEATH_CHANNEL => {
                self.maxless_parts = Default::default();
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn set_maxless_origin(&mut self, origin: Option<BigInt>) {
        // The first frame arrives as a Join, even if its origin is zero.
        // Remember it through dimension travel until the next backend login.
        self.maxless_seen |= origin.is_some();
        if self.maxless_origin != origin {
            self.maxless_preview = None;
            self.maxless_camera = None;
            self.debug_query.forget_target();
            self.maxless_item_prefixes = Default::default();
            if let Some(position) = &origin {
                if let Some(ceiling) = &mut self.maxless_ceiling {
                    ceiling.project(position);
                }
            } else {
                self.maxless_ceiling = None;
            }
            self.maxless_origin = origin;
        }
    }
}

impl Game<'_> {
    /// The server has parked the old frame. Its last block and entity
    /// animations must not change the motion carried into the next frame.
    pub(in crate::game) fn maxless_motion_held(&self) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|r| r.maxless_hold_since.is_some())
    }

    /// Keep quick crossings quiet. A repeated hold belongs to the same wait.
    #[cfg(feature = "horizon-extras")]
    pub(in crate::game) fn maxless_terrain_delayed(&self) -> bool {
        self.remote
            .as_ref()
            .and_then(|r| r.maxless_hold_since)
            .is_some_and(|start| self.ticks.saturating_sub(start) >= 20)
    }

    pub(in crate::game) fn remote_item_projection(&self) -> Option<Projection<'_>> {
        let remote = self.remote.as_ref()?;
        let origin = remote.maxless_origin.as_ref()?;
        Some(Projection::cached(origin, &remote.maxless_item_prefixes))
    }

    /// The first ceiling announcement belongs to this Overworld session.
    /// Repeated joins cannot move an existing roof.
    pub(super) fn receive_maxless_ceiling(&mut self, data: &[u8]) {
        if let Some(remote) = self.remote.as_mut()
            && remote.logged_in
            && remote.maxless_ceiling.is_none()
            && let Some(origin) = remote.maxless_origin.as_ref()
            && let Some(climate) = self.world.vertical_climate
        {
            remote.maxless_ceiling = horizon_client::maxless::terrain::CeilingSky::from_hint(
                data,
                origin,
                climate.spacing,
            );
        }
    }

    pub(in crate::game) fn maxless_sky_visibility(&self, y: f64) -> f32 {
        let Some(origin) = self.remote_y_origin() else {
            return 1.0;
        };
        let roof = self
            .remote
            .as_ref()
            .and_then(|r| r.maxless_ceiling.as_ref())
            .map_or(1.0, |sky| sky.visibility(y));
        horizon_client::maxless::sky_visibility(origin, y).min(roof)
    }

    /// Roll back only the denied start. Running the normal release would
    /// send another action and could launch a trident. A key still held
    /// retries through the ordinary click delay.
    pub(super) fn receive_maxless_rejected_use(&mut self, data: &[u8]) {
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        if remote.logged_in
            && remote.maxless_origin.is_some()
            && remote.maxless_use.reject(data, &mut self.using)
        {
            remote.use_item = None;
            self.use_start = Default::default();
            self.end_mod_use();
        }
    }

    /// An invalid or stale supplement cannot replace a spawn marker, change
    /// the origin or affect teleport handling. It is safe to lose this hint.
    pub(super) fn receive_maxless_death(&mut self, data: &[u8]) {
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        let Recovery::Joined(join) = remote.maxless_recovery else {
            return;
        };
        let data = match remote.maxless_parts.push(true, data, ADDRESS_BYTES + 21) {
            Ok(None) => return,
            result => {
                remote.maxless_recovery = Recovery::Closed;
                let Ok(Some(data)) = result else { return };
                data
            }
        };
        if remote.logged_in
            && remote.level == "minecraft:overworld"
            && remote.maxless_pending.is_none()
            && self.level.last_death.is_none()
            && let Some(frame) = remote.maxless_origin.as_ref()
            && let Some((origin, pos)) = decode_death(&data, join, frame)
        {
            self.level.last_death = Some(("minecraft:overworld".into(), pos));
            self.level.maxless_death_origin = Some(origin);
        }
    }

    fn driven_step(&self) -> Option<DrivenStep> {
        let m = self.driven_mount()?;
        m.rider?;
        Some(DrivenStep {
            uuid: *self.persist.uuids.get(&m.id)?,
            species: m.species(),
            position: m.position,
            velocity: m.velocity,
        })
    }

    /// The old frame no longer accepts motion. Only the seat lookup after
    /// placement has a timeout, so a slow save cannot start a fall.
    pub(super) fn wait_for_maxless_window(&mut self) -> bool {
        let Some(remote) = &mut self.remote else {
            return false;
        };
        if self.screen == super::Screen::Dead {
            remote.maxless_hold_since = None;
            remote.maxless_remount = Remount::default();
            return false;
        }
        if remote.maxless_hold_since.is_some() {
            return true;
        }
        let remount = &mut remote.maxless_remount;
        let waiting = wait_for_window(&mut remount.wait, self.riding.is_some());
        if remount.wait == 0 && self.riding.is_none() {
            remount.step = None;
        }
        waiting
    }

    /// A correction can be queued for interpolation even when the displayed
    /// pose and velocity have not changed yet.
    pub(in crate::game) fn correct_maxless_mount(&mut self, id: u32) {
        if let Some(remote) = &mut self.remote
            && let Some(step) = &remote.maxless_remount.step
            && self.persist.uuids.get(&id) == Some(&step.uuid)
        {
            remote.maxless_remount.step = None;
        }
    }

    pub(super) fn resume_maxless_mount(&mut self, keys: super::Keys) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        if remote.maxless_hold_since.is_some() || remote.maxless_remount.wait != 0 {
            return;
        }
        let Some(step) = remote.maxless_remount.step.take() else {
            return;
        };
        let Some(id) = self.riding else { return };
        if remote.stepped.get(&(id as i32)).is_some_and(|h| h.active()) {
            return;
        }
        // The network id can change. Require the same controller, UUID and
        // exact translated pose. Only the old velocity survives the pause.
        if let Some(m) = self.driven_mount()
            && self.persist.uuids.get(&id) == Some(&step.uuid)
            && m.species() == step.species
            && m.position == step.position
            && m.velocity == Vec3::ZERO
            && let Some(m) = self.mob_index.get_mut(&mut self.mobs, id)
        {
            // The vehicle normally reads last tick's movement. A rider may
            // have released a key during the wait. Sample the active controls
            // after controller and mod input, before the first resumed step.
            let [strafe, forward] =
                horizon_client::input::modify_input(keys.direction(), None, None);
            m.velocity = step.velocity;
            m.rider = Some(horizon_client::mobs::equine::Rider {
                strafe,
                forward,
                jumping: keys.jump,
                sneak: keys.shift,
                sprint: self.player.as_ref().is_some_and(|player| player.sprinting),
                ..Default::default()
            });
        }
    }

    pub(super) fn receive_maxless_origin(&mut self, data: &[u8]) -> Result<()> {
        let Some(remote) = self.remote.as_mut() else {
            return Ok(());
        };
        if !remote.logged_in || remote.level != "minecraft:overworld" {
            return Err("Maxless origin outside the overworld".into());
        }
        if remote.maxless_pending.is_some() {
            return Err("second Maxless origin before teleport".into());
        }
        let Some(data) = remote.maxless_parts.push(false, data, ADDRESS_BYTES + 7)? else {
            return Ok(());
        };
        let Marker { change, id, origin } =
            decode(&data, remote.maxless_origin.as_ref()).ok_or("invalid Maxless origin")?;
        remote.maxless_recovery.origin(change, id);
        if change == Change::Hold {
            if remote.maxless_hold_since.is_none() {
                remote.maxless_hold_since = Some(self.ticks);
                let step = self.driven_step();
                if let Some(remote) = &mut self.remote {
                    remote.maxless_remount = Remount { wait: 0, step };
                }
            }
            return Ok(());
        }
        if let Change::Join(spacing) = change {
            if self
                .world
                .vertical_climate
                .is_some_and(|v| v.spacing != spacing)
            {
                return Err("Maxless spacing changed within a level".into());
            }
            if remote
                .maxless_origin
                .as_ref()
                .is_some_and(|old| old != &origin)
            {
                return Err("Maxless origin changed without a teleport".into());
            }
            // SpawnInfo supplied this local block before announcing the
            // origin. Repeated joins must not re-anchor it after a shift.
            if self.level.maxless_death_origin.is_none()
                && self
                    .level
                    .last_death
                    .as_ref()
                    .is_some_and(|(dimension, _)| dimension == "minecraft:overworld")
            {
                self.level.maxless_death_origin = Some(origin.clone());
            }
            let first = remote.maxless_origin.is_none();
            self.world.vertical_climate =
                Some(horizon_client::maxless::climate(&origin, spacing.into()));
            self.streaming.biome_zoom = self
                .streaming
                .biome_zoom
                .with_quart_origin_y(horizon_client::maxless::biome_quart_y(&origin));
            remote.set_maxless_origin(Some(origin));
            // The login body can appear a frame before its height message.
            // Discard a request made without a frame and try the exact slot.
            if first && self.lod_source_attempted {
                self.clear_lod_for_world_entry();
            }
            self.world.vertical_window = true;
            self.streaming.use_server_lighting();
            self.sync_maxless_command_y();
        } else {
            remote.maxless_pending = Some(Marker { change, id, origin });
        }
        Ok(())
    }

    pub(super) fn enter_maxless_window(
        &mut self,
        Marker { change, origin, .. }: Marker,
        teleport: &play::PlayerPosition,
    ) -> Result<()> {
        use play::relative::{X, Y, Z};
        if teleport.relatives & (X | Y | Z) != 0 || !teleport.position.iter().all(|p| p.is_finite())
        {
            return Err("Maxless window requires an absolute finite position".into());
        }
        let mut preview = self.remote.as_mut().and_then(|r| r.maxless_preview.take());
        let Some(remote) = self.remote.as_ref() else {
            return Ok(());
        };
        let spacing = self
            .world
            .vertical_climate
            .ok_or("Maxless move before join")?
            .spacing;
        let [x, y, z] = teleport.position;
        let center = (x.floor() as i32 >> 4, z.floor() as i32 >> 4);
        let translation = remote
            .maxless_origin
            .as_ref()
            .filter(|_| matches!(change, Change::Rebase | Change::Remount))
            .and_then(|old| i32::try_from(&origin - old).ok())
            // A multiplayer split or merge can shift a stationary player by
            // several slabs. Keep the confirmed overlap for every such move.
            .filter(|dy| {
                dy % SLAB_HEIGHT == 0 && dy.unsigned_abs() < self.world.shape.height as u32
            });
        // Promoting a secondary slot can replace a seat without moving local zero.
        let stride = translation.filter(|dy| *dy != 0);
        let overlap = horizon_client::spans::time("window_overlap", || {
            stride.map_or_else(Vec::new, |dy| {
                self.maxless_overlap(center, dy, preview.as_deref_mut())
            })
        });
        let continuity = if change == Change::Rebase
            && !self.replay.playing()
            && !overlap.is_empty()
            && remote.predictions.is_empty()
            && let (Some(body), Some(dy)) = (&self.player, stride)
        {
            continued_step(
                self.previous_position,
                body.position,
                Vec3::new(x, y, z),
                dy,
                remote.maxless_camera,
                remote.maxless_steps.iter().copied(),
            )
        } else {
            None
        };
        let camera = remote.maxless_camera.zip(stride);
        // A speculative client block could still be present in its GPU mesh.
        // Only transfer confirmed geometry between column addresses.
        let reuse = stride.filter(|_| remote.predictions.is_empty() && !overlap.is_empty());

        // Forgetting all columns also retires worker job sequence numbers.
        // Late old meshes/lights cannot attach to newly reused column keys.
        self.streaming.use_server_lighting();
        // A continuous remount replaces the seat but shares the same terrain
        // overlap as a rebase. Jumps have no stride and cannot reach this path.
        let shift = reuse.filter(|_| !self.replay.playing());
        self.reset_lod(shift.map(|dy| (dy, center)));
        let mut clean = horizon_client::streaming::WindowMeshes::default();
        if let Some(dy) = reuse {
            let retained = overlap.iter().map(|c| (c.chunk.x, c.chunk.z)).collect();
            let mut gone = self.world.chunks.keys().copied().collect();
            let transfer = MeshTransfer {
                dy,
                columns: &retained,
                clean: &mut clean,
            };
            horizon_client::spans::time("window_transfer", || {
                self.forget_remote_columns_body(&mut gone, false, Some(transfer));
            });
        } else {
            self.forget_all_remote_columns();
        }
        self.world.dirty_sections.clear();
        self.world.immediate_sections.clear();
        self.world.dirty_light.clear();
        self.world.seam_light.clear();
        self.world.light_edits.clear();
        self.world.light_checks.clear();
        self.world.block_names.clear();
        self.world.chest_openers.clear();
        self.world.modified.clear();
        self.streaming.free(self.pending_uploads.take_all());
        if let Some(renderer) = self.renderer.as_mut() {
            // The old camera matrix cannot sample the new local coordinates.
            renderer.reset_shader_pack_history();
        }
        self.clear_client_particles();
        self.debug_subscriber.drop_level();
        self.destroying.clear();
        self.native_camera_frame = None;
        self.riding = None;
        self.mining = None;
        if self
            .remote
            .as_ref()
            .is_some_and(|remote| remote.is_destroying)
        {
            self.reset_attack_strength();
        }
        if let Some(body) = self.player.as_mut() {
            body.old_position = Vec3::new(x, y, z);
            body.is_passenger = false;
            body.history.clear();
            body.ground.supporting_block = None;
            if change == Change::Jump {
                body.fall_distance = 0.0;
                body.ground = Default::default();
                body.collision = Default::default();
            }
        }
        if let Some(remote) = self.remote.as_mut() {
            self.world.vertical_climate =
                Some(horizon_client::maxless::climate(&origin, spacing.into()));
            self.streaming.biome_zoom = self
                .streaming
                .biome_zoom
                .with_quart_origin_y(horizon_client::maxless::biome_quart_y(&origin));
            remote.set_maxless_origin(Some(origin));
            self.world.vertical_window = true;
            let held = remote.maxless_hold_since.take().is_some();
            remote.maxless_remount = if change == Change::Remount {
                self.mount = Default::default();
                let step = translation.filter(|_| held).and_then(|dy| {
                    let mut step = remote.maxless_remount.step.take()?;
                    step.position.y = horizon_client::maxless::translated_y(step.position.y, -dy);
                    Some(step)
                });
                Remount { wait: 20, step }
            } else {
                Remount::default()
            };
            remote.maxless_steps.clear();
            remote.maxless_camera = None;
            remote.predictions.clear();
            remote.placing = None;
            remote.use_target = None;
            // Never send an ABORT in a different coordinate frame, or reuse
            // the old item's dig clock when the new local position matches.
            remote.destroying = None;
            remote.destroying_item = None;
            remote.destroy_delay = 0;
            remote.is_destroying = false;
            remote.ghast_dismount = None;
            remote.viewed.clear();
        }
        self.sync_maxless_command_y();
        // Normal packet ingress replaces these temporary columns with the
        // authoritative snapshots, including all block entities and heightmaps.
        // No empty mesh is needed to replace a mesh we did not move.
        // The overlap can still contain air confirmed by the previous
        // packet. Keep it separate from the unobserved padding.
        let defer_air = !horizon_client::mesher::has_section_geometry();
        let carry_air = shift.is_some()
            && self
                .renderer
                .as_ref()
                .is_some_and(|r| r.lod_handoff().is_some());
        let install = horizon_client::spans::guard("window_install");
        let columns = overlap.into_iter().map(
            |PreparedColumn {
                 chunk,
                 occupied,
                 known_air,
             }| {
                let mut floor = SectionMask::EMPTY;
                if (chunk.x, chunk.z) == center {
                    // Remesh the floor in the same frame as the coordinate change.
                    for block_y in [y.floor() as i32, (y - 1.0).floor() as i32] {
                        if let Some(sy) = chunk.section_index(block_y) {
                            floor.insert(sy);
                        }
                    }
                }
                let column = (chunk.x, chunk.z);
                let dirty = if defer_air {
                    // Include recently emptied sections with a resident mesh.
                    // The transfer only restores bits for sections it moved.
                    let moved = self.renderer.as_mut().map_or(SectionMask::EMPTY, |r| {
                        let moved = r.window_detail(column);
                        // The distant island must not cover the real island
                        // while the server resends its empty neighbours.
                        // Only meshes that moved can need rebuilding.
                        if carry_air && !known_air.is_empty() {
                            r.confirm_window_air(column, known_air);
                        }
                        moved
                    });
                    moved | occupied
                } else {
                    SectionMask::below(chunk.sections.len())
                };
                (chunk, dirty, floor)
            },
        );
        self.streaming
            .install_window(&mut self.world, clean, columns);
        drop(install);
        if !self.world.immediate_sections.is_empty()
            && let Some(renderer) = self.renderer.as_mut()
        {
            // Even in threaded mode, remesh the one or two sections at the
            // player's feet before this frame can show an empty collision floor.
            let uploads = self.streaming.mesh_immediate(&mut self.world, 1, &[]);
            for (key, mesh) in &uploads {
                renderer.upload(*key, mesh);
            }
            self.streaming.free(uploads);
        }
        // Confirm the original absolute server coordinates. Only retain the
        // local interpolation when that target matches a recent movement
        // sample. The next move still goes through server validation.
        self.remote_teleport(teleport)?;
        if let Some((previous, current)) = continuity
            && let Some(body) = self.player.as_mut()
        {
            body.old_position = previous;
            body.position = current;
            self.previous_position = previous;
            if let (Some(remote), Some((camera, dy))) = (&mut self.remote, camera) {
                remote.maxless_camera =
                    camera.translated(dy, [previous.components(), current.components()]);
            }
        }
        Ok(())
    }

    /// For solo flight, keep a short part of the already travelled
    /// path available to the camera while the server saves. The player's
    /// position, aim, input and all packets still use the normal tick.
    pub(super) fn record_window_camera(&mut self) {
        let Some(remote) = self.remote.as_mut() else {
            return;
        };
        let last = remote.maxless_camera.take();
        let Some(p) = self.player.as_ref() else {
            return;
        };
        if !(self.creative || p.spectator)
            || self.riding.is_some()
            || !self.camera_type.is_first_person()
            || self.replay.playing()
            || remote.maxless_origin.is_none()
            || !remote.predictions.is_empty()
            || !self
                .integrated
                .as_ref()
                .is_some_and(|s| s.published().is_none() && !s.has_split_players())
        {
            return;
        }
        remote.maxless_camera = FlightCamera::step(
            last,
            [self.previous_position.components(), p.position.components()],
        );
    }

    pub(in crate::game) fn window_camera(&self, positions: [[f64; 3]; 2]) -> Option<[[f64; 3]; 2]> {
        let camera = self.remote.as_ref()?.maxless_camera?;
        (camera.logical == positions).then_some(camera.visible)
    }

    /// Begin translating immutable section references before the player
    /// reaches the 32 or 224 boundary. One bounded batch per display frame.
    /// Neither collision nor rendering sees these snapshots before the
    /// corresponding position marker is accepted.
    pub(in crate::game) fn prepare_window_overlap(&mut self) {
        if self.replay.playing()
            || !self
                .integrated
                .as_ref()
                .is_some_and(|s| s.published().is_none() && !s.has_split_players())
        {
            return;
        }
        let (Some(remote), Some(body)) = (&mut self.remote, &self.player) else {
            return;
        };
        if remote.maxless_origin.is_none() || !remote.predictions.is_empty() {
            return;
        }
        let pos = body.position;
        // Start 80 blocks ahead in motion. Also prepare the closest edge
        // while parked within 32 blocks of it. A player arriving at 217
        // can cross 224 before the first complete scan from a cold start.
        let step = pos.y - body.old_position.y;
        let parked = step.abs() <= 0.01;
        let dy = if (pos.y < 112. && step < -0.01) || (parked && pos.y < 64.) {
            -STRIDE
        } else if (pos.y > 144. && step > 0.01) || (parked && pos.y > 192.) {
            STRIDE
        } else {
            return;
        };
        let center = (pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4);
        let radius = self.streaming.radius.saturating_add(1).clamp(2, 33);
        if remote
            .maxless_preview
            .as_ref()
            .is_none_or(|p| !p.compatible(dy, radius))
        {
            remote.maxless_preview = Some(Box::new(Preview::new(dy, center, radius)));
        }
        let preview = remote.maxless_preview.as_mut().unwrap();
        preview.center = center;
        preview.advance(&self.world.chunks, self.world.air.0);
        if let Some(renderer) = &mut self.renderer {
            horizon_client::spans::time("window_mesh_preview", || renderer.prepare_window_meshes());
        }
    }

    /// Keep the collision scene around the player during an overlapping rebase.
    /// Only share immutable sections; cached absolute heights and entity positions
    /// belong to the old window. Bound the temporary view to a nearby
    /// neighborhood even at very large render distances.
    fn maxless_overlap(
        &self,
        (cx, cz): (i32, i32),
        dy: i32,
        mut preview: Option<&mut Preview>,
    ) -> Vec<PreparedColumn> {
        if self.world.chunks.is_empty() {
            return Vec::new();
        }
        // Keep a mesh-neighbor ring through a 32-chunk detailed view.
        let radius = self.streaming.radius.saturating_add(1).clamp(2, 33);
        let shift = WindowShift::new(dy);
        let capacity = self
            .world
            .chunks
            .len()
            .min((2 * radius + 1).pow(2) as usize);
        let mut columns = Vec::with_capacity(capacity);
        for x in cx - radius..=cx + radius {
            for z in cz - radius..=cz + radius {
                if let Some(chunk) = self.world.chunks.get(&(x, z)) {
                    let column = preview
                        .as_deref_mut()
                        .and_then(|p| p.take(dy, chunk))
                        .unwrap_or_else(|| shift.prepare(chunk, self.world.air.0));
                    columns.push(column);
                }
            }
        }
        // A prediction is local until confirmed. Undo any such edits in the
        // shared neighborhood before its old acknowledgements become irrelevant.
        if let Some(remote) = &self.remote {
            for (&[x, y, z], prediction) in &remote.predictions {
                if let Some(column) = columns
                    .iter_mut()
                    .find(|c| (c.chunk.x, c.chunk.z) == (x >> 4, z >> 4))
                    && let Some(y) = y.checked_sub(dy)
                {
                    // Match apply_block_write for a state this client lacks.
                    let state = prediction.state.max(0) as u32;
                    let known = horizon_client::chunk::known_block_state(state);
                    let chunk = Arc::make_mut(&mut column.chunk);
                    chunk.set(x & 15, y, z & 15, if known { state } else { 0 });
                    column.occupied = occupied_sections(chunk, self.world.air.0);
                }
            }
        }
        columns
    }

    pub(in crate::game) fn remote_y_origin(&self) -> Option<&BigInt> {
        self.remote.as_ref()?.maxless_origin.as_ref()
    }

    /// Keep the regular position array local for controls that feed it back to
    /// the game. A JSON number cannot represent every logical block coordinate.
    pub(in crate::game) fn add_maxless_coordinates(&self, player: &mut serde_json::Value, y: f64) {
        if let Some(origin) = self.remote_y_origin() {
            horizon_client::maxless::compact::status(player, origin);
            player["window_min_y"] = self.world.shape.min_y.into();
            player["window_height"] = self.world.shape.height.into();
            player["global_y"] = position_y(origin, y).into();
            if let Some(body) = &self.player
                && body.position.y == y
                && let Some(interval) = self.window_camera([
                    self.previous_position.components(),
                    body.position.components(),
                ])
            {
                player["interpolated_y"] = interval.map(|v| v[1]).into();
                player["interpolated_xz"] = interval.map(|v| [v[0], v[2]]).into();
            }
            // Match the recovery compass. Do not expose an unreachable
            // death origin or a different dimension's coordinates.
            player["recovery_target"] = serde_json::json!(
                self.local_last_death()
                    .filter(|(dimension, _)| dimension == "minecraft:overworld")
                    .map(|(_, pos)| pos)
            );
        }
    }
}

pub(super) fn wait_for_window(left: &mut u8, finished: bool) -> bool {
    if finished {
        *left = 0;
    }
    if *left == 0 {
        return false;
    }
    *left -= 1;
    true
}

fn continued_step(
    previous: Vec3,
    current: Vec3,
    target: Vec3,
    dy: i32,
    camera: Option<FlightCamera>,
    mut recent: impl Iterator<Item = Vec3>,
) -> Option<(Vec3, Vec3)> {
    let shifted = |v: Vec3| Vec3::new(v.x, horizon_client::maxless::translated_y(v.y, -dy), v.z);
    let (a, b) = (shifted(previous), shifted(current));
    let distance = |p: Vec3, q: Vec3| Vec3::new(p.x - q.x, p.y - q.y, p.z - q.z).length_squared();
    // Four blocks covers terminal falling speed. Only extend that for
    // the exact step already seen by the private flight camera.
    let same_flight =
        camera.is_some_and(|c| c.logical == [previous.components(), current.components()]);
    // The target may be several client ticks behind after durable disk I/O.
    // Keep at most six blocks of already simulated displacement and leave
    // headroom for the next tick. Never advance past an unmatched correction.
    ((distance(a, b) <= 16.0 || same_flight)
        && distance(b, target) <= 36.0
        && (distance(a, target) < 1e-12
            || distance(b, target) < 1e-12
            || recent.any(|p| distance(shifted(p), target) < 1e-12))
        && horizon_client::maxless::covers(b.y))
    .then_some((a, b))
}

/// Meshes are re-addressed before the streamer's old sequence numbers retire.
pub(super) struct MeshTransfer<'a> {
    pub dy: i32,
    pub columns: &'a horizon_client::fast_hash::FxHashSet<(i32, i32)>,
    pub clean: &'a mut horizon_client::streaming::WindowMeshes,
}

/// A hold can straddle a simulation tick even if the disk transaction
/// itself finishes in 15 ms. Build up at most one tick of travel during
/// the approach. The same fraction applies to all three axes, so a
/// diagonal follows the path the player took. A hold consumes it only once.
#[derive(Clone, Copy)]
pub(super) struct FlightCamera {
    logical: [[f64; 3]; 2],
    visible: [[f64; 3]; 2],
    delay: f64,
}

impl FlightCamera {
    fn step(last: Option<Self>, [a, b]: [[f64; 3]; 2]) -> Option<Self> {
        let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let distance_sq = d.iter().map(|v| v * v).sum::<f64>();
        // Maximum spectator scroll gives 0.2 speed. Sprint doubles the
        // horizontal acceleration (0.4 / (1 - 0.91)), while vertical
        // motion reaches 0.6 / (1 - 0.6). Allow float roundoff on each
        // axis without accepting faster vertical corrections.
        let sprint = d[1].abs() <= 1.501 && d[0] * d[0] + d[2] * d[2] <= 4.45 * 4.45;
        if !distance_sq.is_finite() || (distance_sq > 16.0 && !sprint) {
            return None;
        }
        let prior = last.filter(|c| c.logical[1] == a);
        let start = prior.map_or(a, |c| c.visible[1]);
        let delay = prior.map_or(0.0, |c| c.delay);
        let gap = if d[1] < 0.0 {
            b[1] - 32.0
        } else {
            224.0 - b[1]
        };
        let reversed = (0..3).map(|i| (a[i] - start[i]) * d[i]).sum::<f64>() < 0.0;
        let delay = if distance_sq == 0.0 || reversed {
            0.0
        } else if d[1].abs() > 0.25 && gap < 80.0 {
            // Usually spread the interval over a second. Starting next
            // to the boundary can leave only a few ticks. Share the
            // unfilled part between them, with a cap on any one step.
            let steps = 1.0 + (gap / d[1].abs()).ceil().max(0.0);
            (delay + ((1.0 - delay) / steps).clamp(0.05, 0.15)).min(1.0)
        } else {
            (delay - 0.05).max(0.0)
        };
        if start == a && delay == 0.0 {
            return None;
        }
        Some(Self {
            logical: [a, b],
            visible: [start, std::array::from_fn(|i| b[i] - d[i] * delay)],
            delay,
        })
    }

    fn translated(self, dy: i32, positions: [[f64; 3]; 2]) -> Option<Self> {
        let shift = |[x, y, z]: [f64; 3]| [x, horizon_client::maxless::translated_y(y, -dy), z];
        (self.logical.map(shift) == positions).then(|| Self {
            logical: positions,
            visible: self.visible.map(shift),
            delay: self.delay,
        })
    }
}

fn occupied_sections(chunk: &Chunk, air: u32) -> SectionMask {
    chunk
        .sections
        .iter()
        .enumerate()
        .filter_map(|(sy, s)| (!s.is_uniform(air)).then_some(sy))
        .collect()
}

struct PreparedColumn {
    chunk: Arc<Chunk>,
    occupied: SectionMask,
    known_air: SectionMask,
}

/// At most one approaching frame. The weak identity check detects both a
/// new server packet and a copy-on-write block/light edit. Holding a weak
/// reference prevents a freed chunk address from being recycled underneath
/// a preview, without keeping the original column's contents alive.
pub(super) struct Preview {
    shift: WindowShift,
    center: (i32, i32),
    radius: i32,
    entries: Vec<Option<(Weak<Chunk>, PreparedColumn)>>,
    cursor: usize,
}

impl Preview {
    fn new(delta: i32, center: (i32, i32), radius: i32) -> Self {
        Self {
            shift: WindowShift::new(delta),
            center,
            radius,
            entries: Vec::with_capacity((2 * radius + 1).pow(2) as usize),
            cursor: 0,
        }
    }

    fn compatible(&self, delta: i32, radius: i32) -> bool {
        self.shift.section_offset * 16 == delta && self.radius == radius
    }

    fn advance(
        &mut self,
        chunks: &horizon_client::fast_hash::FxHashMap<(i32, i32), Arc<Chunk>>,
        air: u32,
    ) {
        let width = 2 * self.radius + 1;
        let count = (width * width) as usize;
        // Index the ring by world coordinates. On a diagonal move only
        // the incoming strips change owners, even when crossing zero.
        let left = self.center.0 - self.radius;
        let top = self.center.1 - self.radius;
        let start_x = left.rem_euclid(width);
        let start_z = top.rem_euclid(width);
        // Packets for the newly exposed band continue to arrive as the
        // player approaches the *next* crossing. Keep revisiting the table
        // so changed columns do not all translate on the crossing frame.
        // Unchanged columns only need a pointer comparison.
        let _span = horizon_client::spans::guard("window_preview");
        let start = std::time::Instant::now();
        let scan = if self.entries.len() == count {
            512
        } else {
            128
        };
        for n in 0..count.min(scan) {
            let i = self.cursor;
            self.cursor = if i + 1 == count { 0 } else { i + 1 };
            let x = left + (i as i32 / width - start_x).rem_euclid(width);
            let z = top + (i as i32 % width - start_z).rem_euclid(width);
            if i == self.entries.len() {
                self.entries.push(None);
            }
            let slot = &mut self.entries[i];
            let chunk = chunks.get(&(x, z));
            if slot.as_ref().map(|(source, _)| source.as_ptr()) != chunk.map(Arc::as_ptr) {
                *slot = chunk.map(|c| (Arc::downgrade(c), self.shift.prepare(c, air)));
            }
            if n % 8 == 7 && start.elapsed() >= std::time::Duration::from_micros(160) {
                break;
            }
        }
    }

    fn take(&mut self, delta: i32, chunk: &Arc<Chunk>) -> Option<PreparedColumn> {
        if self.shift.section_offset * 16 != delta {
            return None;
        }
        let width = 2 * self.radius + 1;
        let x = chunk.x.rem_euclid(width);
        let z = chunk.z.rem_euclid(width);
        // The server may confirm a different centre before a complete
        // sweep. A slot left over from the old strip must never substitute
        // for a new column with the same remainder.
        let (source, prepared) = self.entries.get_mut((x * width + z) as usize)?.take()?;
        (source.as_ptr() == Arc::as_ptr(chunk)).then_some(prepared)
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // A reversal can retire thousands of unused snapshots together.
        if self.entries.iter().flatten().take(64).count() == 64 {
            let entries = std::mem::take(&mut self.entries);
            let len = entries.len();
            horizon_client::chunk::free_columns(entries, len);
        }
    }
}

struct WindowShift {
    section_offset: i32,
    unseen: Arc<Section>,
    sky: Arc<SkyFrame>,
}

impl WindowShift {
    fn new(dy: i32) -> Self {
        // Until the full packet arrives, every exposed section uses dark air
        // and every column samples its own solved edge light.
        Self {
            section_offset: dy >> 4,
            unseen: Arc::new(Section {
                light: Light::Uniform(0),
                ..Section::default()
            }),
            sky: Arc::new(SkyFrame::new(Box::new([]), i32::MAX, [None; 256])),
        }
    }

    fn prepare(&self, chunk: &Chunk, air: u32) -> PreparedColumn {
        let count = chunk.sections.len();
        let padding = self.section_offset.unsigned_abs() as usize;
        let overlap = if chunk.partial_window {
            // Its empty tail may itself be padding from an earlier step.
            SectionMask::EMPTY
        } else if self.section_offset >= 0 {
            SectionMask::below(count.saturating_sub(padding))
        } else {
            SectionMask::below(count).from(padding)
        };
        let chunk = Arc::new(self.translate(chunk));
        let occupied = occupied_sections(&chunk, air);
        PreparedColumn {
            chunk,
            occupied,
            known_air: overlap & !occupied,
        }
    }

    fn translate(&self, chunk: &Chunk) -> Chunk {
        let count = chunk.sections.len();
        let padding = (self.section_offset.unsigned_abs() as usize).min(count);
        let mut sections = Vec::with_capacity(count);
        if self.section_offset >= 0 {
            sections.extend_from_slice(&chunk.sections[padding..]);
            sections.resize(count, Arc::clone(&self.unseen));
        } else {
            sections.resize(padding, Arc::clone(&self.unseen));
            sections.extend_from_slice(&chunk.sections[..count - padding]);
        }
        let mut translated =
            Chunk::from_shared_sections(chunk.x, chunk.z, chunk.layout(), sections);
        translated.sky_frame = Some(Arc::clone(&self.sky));
        translated.partial_window = true;
        translated.light_loaded = chunk.light_loaded;
        translated.lit = true;
        translated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxless_flight_camera_crosses_both_ways_with_or_without_a_skipped_tick() {
        for delta in [-128i32, 128] {
            for stride in [1.5, 3.75] {
                for held in [false, true] {
                    let dy = stride * f64::from(delta.signum());
                    let mut last = None;
                    let mut y = 128.0;
                    let mut shown = y;
                    let advance =
                        |pair: [f64; 2], last: &mut Option<FlightCamera>, shown: &mut f64| {
                            *last = FlightCamera::step(*last, pair.map(|v| [0.0, v, 0.0]));
                            let [start, end] = last.map_or(pair, |c| c.visible.map(|v| v[1]));
                            assert_eq!(start, *shown);
                            assert!(((end - start) / dy - 1.0).abs() <= 0.05001);
                            assert!(((pair[1] - end) / dy).abs() <= 1.00001);
                            assert!((end - pair[1]) * dy <= 0.0);
                            *shown = end;
                        };
                    while (32.0..=224.0).contains(&y) {
                        advance([y, y + dy], &mut last, &mut shown);
                        y += dy;
                    }
                    if held {
                        advance([y, y], &mut last, &mut shown);
                    }
                    let camera = last.unwrap();
                    let shift = |p| p - f64::from(delta);
                    last =
                        camera.translated(delta, camera.logical.map(|[x, y, z]| [x, shift(y), z]));
                    assert!(last.is_some());
                    y = shift(y);
                    shown = shift(shown);
                    // At terminal speed the next approach begins only
                    // 12 ticks after this crossing.
                    for _ in 0..if stride > 2.0 { 12 } else { 21 } {
                        advance([y, y + dy], &mut last, &mut shown);
                        y += dy;
                    }
                    if held || stride < 2.0 {
                        assert_eq!(shown, y);
                    }
                }
            }
        }
    }

    #[test]
    fn maxless_sprinting_diagonal_preserves_the_path_for_both_crossings() {
        for dy in [-128, 128] {
            let sign = f64::from(dy).signum();
            // Maximum scroll, Ctrl+W+D and Space or Shift. These are
            // the terminal per-axis distances recorded in the native game.
            let at = |tick: i32| {
                let i = f64::from(tick);
                Vec3::new(
                    0.5 - i * 3.142697,
                    128.0 + sign * 1.50000006 * i,
                    0.5 + i * 3.142697,
                )
            };
            let mut last = None;
            for i in 0..64 {
                let pair = [at(i).components(), at(i + 1).components()];
                last = FlightCamera::step(last, pair);
            }
            let a = at(63);
            let b = at(64);
            let target = Vec3::new(b.x, b.y - f64::from(dy), b.z);
            let check = |camera, pos| continued_step(a, b, pos, dy, camera, std::iter::empty());
            let (previous, current) = check(last, target).unwrap();
            assert_eq!(current, target);
            assert!(
                last.unwrap()
                    .translated(dy, [previous.components(), current.components()])
                    .is_some()
            );
            assert!(check(None, target).is_none());
            assert!(check(last, Vec3::new(target.x + 0.01, target.y, target.z)).is_none());
            let held = FlightCamera::step(last, [b.components(); 2]).unwrap();
            assert!(check(Some(held), target).is_none());
            assert_eq!(held.visible[1], b.components());
            for (start, expected) in held.visible[0].iter().zip(a.components()) {
                assert!((start - expected).abs() < 1e-10);
            }
            assert!(FlightCamera::step(Some(held), [b.components(); 2]).is_none());
        }
        for step in [[4.46, 1.5, 0.0], [3.14, 1.6, 3.14], [0.0, 4.01, 0.0]] {
            assert!(
                FlightCamera::step(None, [[0., 220., 0.], [step[0], 220. + step[1], step[2]]])
                    .is_none()
            );
        }
    }

    #[test]
    fn maxless_short_diagonal_approach_keeps_accelerating_through_the_hold() {
        // First eight spectator ticks from rest seven blocks from the
        // boundary, then a hold while the server replaces the window.
        for sign in [1.0, -1.0] {
            let start = if sign > 0.0 { 217.0 } else { 39.0 };
            let mut a = [0.5, start, 0.5];
            let mut last = None;
            let mut speed = 0.0;
            for (y, side) in [
                (0.600, 0.1414),
                (1.560, 0.4115),
                (2.736, 0.7988),
                (4.042, 1.2926),
                (5.425, 1.8833),
                (6.855, 2.5624),
                (8.313, 3.3217),
                (9.788, 4.1541),
                (9.788, 4.1541),
            ] {
                let b = [0.5 - side, start + sign * y, 0.5 + side];
                let next = FlightCamera::step(last, [a, b]).unwrap();
                let [from, to] = next.visible;
                assert_eq!(from, last.map_or(a, |prev| prev.visible[1]));
                let moved = (0..3)
                    .map(|i| (to[i] - from[i]).powi(2))
                    .sum::<f64>()
                    .sqrt();
                assert!(moved >= speed && moved - speed < 0.61);
                speed = moved;
                a = b;
                last = Some(next);
            }
            assert_eq!(last.unwrap().visible[1], a);
        }
    }

    #[test]
    fn maxless_flight_camera_consumes_its_interval_once_and_rejects_corrections() {
        let mut last = None;
        let at = |y| [8.0, y, 3.5];
        for i in 0..24 {
            let y = 80.0 - f64::from(i) * 2.0;
            last = FlightCamera::step(last, [at(y), at(y - 2.0)]);
        }
        let held = FlightCamera::step(last, [at(32.0); 2]).unwrap();
        assert_eq!(held.visible, [at(34.0), at(32.0)]);
        assert!(FlightCamera::step(Some(held), [at(32.0); 2]).is_none());
        assert!(held.translated(-128, [at(160.0), at(160.25)]).is_none());
        assert!(FlightCamera::step(last, [at(32.0), at(128.0)]).is_none());
        assert!(FlightCamera::step(last, [at(32.0), at(f64::NAN)]).is_none());
        assert!(FlightCamera::step(last, [at(53.0); 2]).is_none());
        let reverse = FlightCamera::step(last, [at(32.0), at(35.0)]).unwrap();
        assert_eq!(reverse.visible, [at(34.0), at(35.0)]);
    }

    #[test]
    fn maxless_diagonal_hold_moves_along_the_same_path_and_never_slides_sideways() {
        let at = |i: i32| {
            let t = f64::from(i);
            [8.5 + 0.5 * t, 68.0 - 1.5 * t, -0.5 + 2.0 * t]
        };
        let mut last = None;
        for i in 0..24 {
            last = FlightCamera::step(last, [at(i), at(i + 1)]);
            let [x, y, z] = last.unwrap().visible[1];
            assert!((x - 8.5 - (68.0 - y) / 3.0).abs() < 1e-10);
            assert!((z + 0.5 - (68.0 - y) * 4.0 / 3.0).abs() < 1e-10);
        }
        let held = FlightCamera::step(last, [at(24); 2]).unwrap();
        assert_eq!(held.visible, [at(23), at(24)]);
        let after = |i| {
            let [x, y, z] = at(i);
            [x, y + 128.0, z]
        };
        let rebased = held.translated(-128, [after(24); 2]).unwrap();
        assert_eq!(rebased.visible, [after(23), after(24)]);
        let mut corrected = after(24);
        corrected[2] += 0.25;
        assert!(held.translated(-128, [after(24), corrected]).is_none());
        assert!(FlightCamera::step(Some(rebased), [after(24), after(25)]).is_none());
        assert!(FlightCamera::step(None, [[8.0, 31.0, 1.0], [8.0, 31.0, 2.0]]).is_none());
    }

    #[test]
    fn denied_start_stops_only_the_matching_predicted_hand() {
        let mut pending = UsePrediction::default();
        // The block click passed, then the offhand shield started.
        let mut using = Some((40, 0));
        pending.started(7, 9, using);
        using = Some((40, 59));
        assert!(!pending.reject(&8_i32.to_be_bytes(), &mut using));
        pending.acknowledge(8);
        assert_eq!(using, Some((40, 59)));
        assert!(pending.reject(&9_i32.to_be_bytes(), &mut using));
        assert_eq!(using, None);

        // A held key can now try again. A duplicate or delayed refusal must
        // never cancel the new attempt, even in that same slot.
        using = Some((40, 0));
        pending.started(9, 10, using);
        assert!(!pending.reject(&9_i32.to_be_bytes(), &mut using));
        pending.acknowledge(10);
        assert!(!pending.reject(&10_i32.to_be_bytes(), &mut using));
        assert_eq!(using, Some((40, 0)));
    }

    #[test]
    fn denied_start_does_not_release_a_replaced_or_locally_claimed_use() {
        let mut pending = UsePrediction::default();
        pending.started(1, 2, Some((0, 0)));
        let mut current = Some((40, 5));
        assert!(!pending.reject(&2_i32.to_be_bytes(), &mut current));
        pending.started(2, 2, current);
        assert!(!pending.reject(&2_i32.to_be_bytes(), &mut current));
        assert_eq!(current, Some((40, 5)));
    }

    #[test]
    fn maxless_replay_keeps_a_descent_below_the_crossed_face() {
        let previous = Vec3::new(0.5, 32.0, 0.5);
        let current = Vec3::new(0.5, 32.0_f64.next_down(), 0.5);
        let target = Vec3::new(0.5, 160.0_f64.next_down(), 0.5);
        let (a, b) =
            continued_step(previous, current, target, -128, None, std::iter::empty()).unwrap();
        assert_eq!(a.y, 160.0);
        assert_eq!(b, target);
    }

    #[test]
    fn maxless_shift_replays_only_the_last_matching_movement() {
        let before = Vec3::new(0.5, 31.2, 0.5);
        let after = Vec3::new(0.5, 27.5, 0.6);
        let to = Vec3::new(0.5, 159.2, 0.5);
        let predicted = Vec3::new(0.5, 155.5, 0.6);
        let saved = Vec3::new(0.5, 32.0, 0.5);
        let during_io = Vec3::new(0.5, 160.0, 0.5);
        assert_eq!(
            continued_step(before, after, during_io, -128, None, [saved].into_iter()),
            Some((to, predicted))
        );
        let distant = Vec3::new(0.5, 50.0, 0.5);
        assert!(
            continued_step(
                before,
                after,
                Vec3::new(0.5, 178.0, 0.5),
                -128,
                None,
                [distant].into_iter()
            )
            .is_none()
        );
        let continued_step = |a, b, c, dy| continued_step(a, b, c, dy, None, std::iter::empty());
        assert_eq!(
            continued_step(before, after, to, -128),
            Some((to, predicted))
        );
        assert_eq!(
            continued_step(before, after, predicted, -128),
            Some((to, predicted))
        );
        assert!(continued_step(before, after, Vec3::new(0.5, 159.3, 0.5), -128).is_none());
        assert!(continued_step(before, Vec3::ZERO, to, -128).is_none());
    }

    #[test]
    fn maxless_rider_resumes_immediately_or_after_a_bounded_wait() {
        let mut ticks = 20;
        assert!(wait_for_window(&mut ticks, false));
        assert!(!wait_for_window(&mut ticks, true));
        assert!(!wait_for_window(&mut ticks, false));
        let mut missing = 20;
        for _ in 0..20 {
            assert!(wait_for_window(&mut missing, false));
        }
        assert!(!wait_for_window(&mut missing, false));
    }

    #[test]
    fn maxless_prepared_overlap_follows_only_the_confirmed_source_and_direction() {
        let layout = horizon_client_lib::maxless::SHAPE.column();
        for step in [-STRIDE, STRIDE] {
            let key = (-3, 1);
            let mut old = Chunk::with_layout(key.0, key.1, layout);
            old.set(8, 128, 3, 4);
            let mut columns = horizon_client::fast_hash::FxHashMap::default();
            columns.insert(key, Arc::new(old));
            let prepare = |columns: &_| {
                let mut p = Preview::new(step, key, 2);
                while p.entries.len() < 25 {
                    p.advance(columns, 0);
                }
                p
            };
            let mut p = prepare(&columns);
            let source = &columns[&key];
            assert!(p.take(-step, source).is_none());
            let fresh = p.take(step, source).unwrap();
            assert!(p.take(step, source).is_none());
            assert_eq!(fresh.chunk.get(8, 128 - step, 3), 4);
            let sy = fresh.chunk.section_index(128 - step).unwrap();
            assert_eq!(fresh.occupied, SectionMask::single(sy));
            for i in 0..fresh.chunk.sections.len() {
                let source = i as i32 + step / 16;
                assert_eq!(
                    fresh.known_air.contains(i),
                    (0..fresh.chunk.sections.len() as i32).contains(&source) && i != sy
                );
            }
            // A quick reversal cannot turn padding into confirmed air.
            let reverse = WindowShift::new(-step).prepare(&fresh.chunk, 0);
            assert!(reverse.known_air.is_empty());
            let mut before_edit = prepare(&columns);
            Arc::make_mut(columns.get_mut(&key).unwrap()).set(8, 128, 3, 7);
            assert!(before_edit.take(step, &columns[&key]).is_none());
            let mut before_packet = prepare(&columns);
            let mut refreshing = prepare(&columns);
            let mut departing = prepare(&columns);
            columns.insert(key, Arc::new(Chunk::with_layout(key.0, key.1, layout)));
            assert!(before_packet.take(step, &columns[&key]).is_none());
            // The final packet replaced a provisional column after a
            // complete sweep. An unchanged preview would miss this one.
            for _ in 0..4 {
                refreshing.advance(&columns, 0);
            }
            let new = refreshing.take(step, &columns[&key]).unwrap();
            assert!(new.occupied.is_empty());
            columns.clear();
            for _ in 0..4 {
                departing.advance(&columns, 0);
            }
            assert!(departing.entries.iter().all(Option::is_none));
        }
    }

    #[test]
    fn maxless_diagonal_preview_preserves_overlap_and_rejects_wrapped_columns() {
        let mut columns = horizon_client::fast_hash::FxHashMap::default();
        let layout = horizon_client_lib::maxless::SHAPE.column();
        for (x, z) in [(-2, 2), (0, 0), (3, -3)] {
            columns.insert((x, z), Arc::new(Chunk::with_layout(x, z, layout)));
        }
        let mut p = Preview::new(STRIDE, (0, 0), 2);
        while p.entries.len() < 25 {
            p.advance(&columns, 0);
        }
        let shared = Arc::clone(&p.entries[0].as_ref().unwrap().1.chunk);
        p.center = (2, -2);
        assert!(p.take(STRIDE, &columns[&(3, -3)]).is_none());
        for _ in 0..4 {
            p.advance(&columns, 0);
        }
        let same = p.take(STRIDE, &columns[&(0, 0)]).unwrap();
        assert!(Arc::ptr_eq(&same.chunk, &shared));
        let arrived = p.take(STRIDE, &columns[&(3, -3)]).unwrap();
        assert_eq!((arrived.chunk.x, arrived.chunk.z), (3, -3));
    }

    #[test]
    fn maxless_overlap_keeps_the_floor_in_both_directions_without_wrapping() {
        let mut old = Chunk::with_layout(-3, 1, horizon_client_lib::maxless::SHAPE.column());
        for (y, block) in [
            (-192, 11),
            (-64, 1),
            (63, 2),
            (64, 3),
            (191, 4),
            (192, 5),
            (319, 6),
            (447, 12),
        ] {
            old.set(9, y, 15, block);
        }
        let mut up = WindowShift::new(128).translate(&old);
        assert!(up.partial_window);
        assert!(!old.partial_window);
        assert_eq!(up.get(9, -192, 15), 1);
        assert_eq!(up.get(9, 319, 15), 12);
        assert_eq!(up.get(9, 320, 15), 0);
        assert_eq!(up.get(9, -64, 15), 3);
        assert_eq!(up.get(9, 63, 15), 4);
        assert_eq!(up.get(9, 64, 15), 5);
        assert_eq!(up.get(9, 191, 15), 6);
        assert_eq!(up.get(9, 192, 15), 0);
        let down = WindowShift::new(-128).translate(&old);
        assert_eq!(down.get(9, -65, 15), 0);
        assert_eq!(down.get(9, -64, 15), 11);
        assert_eq!(down.get(9, 447, 15), 6);
        assert_eq!(down.get(9, 63, 15), 0);
        assert_eq!(down.get(9, 64, 15), 1);
        assert_eq!(down.get(9, 191, 15), 2);
        assert_eq!(down.get(9, 319, 15), 4);
        let split = WindowShift::new(384).translate(&old);
        assert_eq!(split.get(9, -192, 15), 5);
        assert_eq!(split.get(9, 63, 15), 12);
        assert_eq!(split.get(9, 64, 15), 0);
        let rejoined = WindowShift::new(-384).translate(&split);
        assert_eq!(rejoined.get(9, 192, 15), 5);
        assert_eq!(rejoined.get(9, 447, 15), 12);
        assert_eq!(rejoined.get(9, 191, 15), 0);
        up.set(9, 64, 15, 7);
        assert_eq!(old.get(9, 192, 15), 5);
    }

    #[test]
    fn maxless_overlap_preserves_section_data_and_isolates_padded_columns() {
        let layout = horizon_client_lib::maxless::SHAPE.column();
        let mut old = Chunk::with_layout(-3, 1, layout);
        old.set(0, 128, 0, 7);
        old.set_biome_cell(0, (128 - old.min_y()) >> 2, 0, 5);
        let section = old.section_index(128).unwrap();
        Arc::make_mut(&mut old.sections[section]).light = Light::Uniform(0xa3);
        old.sky_frame = Some(Arc::new(SkyFrame::new(Box::new([]), 0, [Some(0); 256])));
        old.light_loaded = true;
        old.generated = true;
        old.postprocess.push([0, 128, 0]);
        assert_eq!(old.world_surface(0, 0, |v| v == 0), 129);

        let shift = WindowShift::new(128);
        let mut up = shift.translate(&old);
        let neighbor = shift.translate(&Chunk::with_layout(-2, 1, layout));
        assert_eq!((up.x, up.z), (-3, 1));
        assert_eq!(up.get(0, 0, 0), 7);
        assert_eq!(up.light(0, 0, 0), 0xa3);
        assert_eq!(up.biome(0, 0, 0), 5);
        assert!(up.lit && up.light_loaded);
        assert!(!neighbor.light_loaded);
        assert!(!up.generated && up.postprocess.is_empty());
        assert_eq!(up.world_surface(0, 0, |v| v == 0), 1);
        assert_eq!(old.light(0, old.max_y(), 0), 0xf0);
        assert_eq!(up.light(0, 400, 0), 0);
        assert_eq!(up.light(0, up.max_y(), 0), 0);

        up.set(0, 400, 0, 9);
        assert_eq!(up.get(0, 400, 0), 9);
        assert_eq!(up.get(0, 416, 0), 0);
        assert_eq!(neighbor.get(0, 400, 0), 0);
    }
}
