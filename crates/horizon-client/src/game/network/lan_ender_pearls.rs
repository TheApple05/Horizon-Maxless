//! A player's thrown ender pearls go with them (`ServerPlayer.enderPearls`): when they
//! leave, the pearls are saved in their file and leave the world
//! (`PlayerList.remove`, `ServerPlayer.saveEnderPearls`); at login they are spawned
//! again, each with an `ENDER_PEARL` ticket on its chunk
//! (`ServerPlayer.loadAndSpawnEnderPearls`). So a stasis chamber's pearl stays out of
//! reach while its owner is away, and it is still there when they come back.
use super::{Dim, Game};
use crate::game::region_tasks::SERVER;
use horizon_client::{
    entity_nbt,
    lan::{guest::Guest, playerdata},
    maxless::{self, BigInt},
    projectiles::{Projectile, ProjectileKind},
};
use horizon_core::nbt::Tag;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

#[path = "lan_ender_pearls/references.rs"]
mod references;
use references::Bindings;

/// `ServerPlayer.saveEnderPearls`' list in the player's file.
const PEARLS: &str = "ender_pearls";
/// The level each saved pearl was in (`Level.RESOURCE_KEY_CODEC`).
const DIMENSION: &str = "ender_pearl_dimension";
/// The thrower's current window can differ from the pearl's. Save its
/// own origin, or a compact reference to the block containing the pearl.
const ORIGIN: &str = "MaxlessPearlOrigin";

/// A pearl from a player's file that waits for its chunk to load: it joins its
/// level then, as an entity added to a section that is not loaded yet only
/// ticks once its chunk is. Its `ENDER_PEARL` ticket loads the chunk.
#[derive(Clone)]
pub(super) struct WaitingPearl {
    pub(super) owner: [i32; 4],
    pub(super) dim: Dim,
    pub(super) chunk: (i32, i32),
    pub(super) tag: Tag,
}

impl WaitingPearl {
    /// Back in the form of the player's file.
    fn into_saved(self) -> Tag {
        if self.deferred() {
            self.tag
        } else {
            saved_pearl(self.tag, self.dim, None)
        }
    }

    /// If no window covers this altitude the pearl retains its on-disk
    /// dimension until a later assignment can give its chunk a ticket.
    fn deferred(&self) -> bool {
        self.tag.get(ORIGIN).is_some() && self.tag.get(DIMENSION).is_some()
    }
}

fn saved_pearl(mut tag: Tag, dim: Dim, origin: Option<Tag>) -> Tag {
    if let Tag::Compound(map) = &mut tag {
        if let Some(origin) = origin {
            map.insert(ORIGIN.into(), origin);
        }
        let saved = if map.contains_key(&ORIGIN.into()) {
            Dim::Overworld
        } else {
            dim
        };
        map.insert(DIMENSION.into(), Tag::String(saved.id().into()));
    }
    tag
}

// A fraction just below a face can round onto that face after translation.
// Keep the signed block exact even when the new local fraction loses a bit.
fn translated_y(local: f64, delta: i32) -> f64 {
    let offset = f64::from(delta);
    (local + offset).min((local.floor() + offset + 1.0).next_down())
}

/// Find the one active window containing the pearl. Keep the original tag
/// on a miss and never convert a global altitude to floating point.
fn project_pearl<'a>(
    tag: &mut Tag,
    windows: impl IntoIterator<Item = (Dim, &'a BigInt)>,
    bindings: &Bindings,
) -> Option<Dim> {
    let source = maxless::decode_origin(tag.get(ORIGIN)?).ok()?;
    let Tag::List(pos) = tag.get_mut("Pos")? else {
        return None;
    };
    let [Tag::Double(_), Tag::Double(y), Tag::Double(_)] = &mut pos[..] else {
        return None;
    };
    let local = f64::from_bits(*y);
    let (dim, origin, placed) = windows.into_iter().find_map(|(dim, origin)| {
        // A normal saved height can be waiting while the live player is
        // millions of bits away. Avoid a full-width subtraction per pearl.
        if source.bits().max(origin.bits()) > 32
            && (source.sign() != origin.sign() || source.bits().abs_diff(origin.bits()) > 1)
        {
            return None;
        }
        let y = translated_y(local, i32::try_from(&source - origin).ok()?);
        horizon_client::maxless::covers(y).then_some((dim, origin, y))
    })?;
    *y = placed.to_bits();
    if let Tag::Compound(fields) = tag {
        fields.remove(&DIMENSION.into());
        let updated = bindings
            .marker(dim, placed)
            .unwrap_or_else(|| maxless::encode_y(origin));
        fields.insert(ORIGIN.into(), updated);
    }
    Some(dim)
}

fn store_pearls(guest: &mut Guest, saved: Vec<Tag>) {
    if saved.is_empty() {
        if let Some(Tag::Compound(file)) = &mut guest.saved {
            file.remove(&PEARLS.into());
        }
        return;
    }
    let file = guest
        .saved
        .get_or_insert_with(|| Tag::Compound(Default::default()));
    if let Tag::Compound(file) = file {
        file.insert(PEARLS.into(), Tag::List(saved));
    }
}

fn referenced(tag: &Tag) -> bool {
    matches!(tag.get(ORIGIN), Some(Tag::Compound(_)))
}

fn bind_thrower(tag: &mut Tag, owner: [i32; 4], maxless: bool) {
    // A missing thrower comes from the player's file. A compact reference
    // can only teleport its owning profile, even if a saved Owner went stale
    // during an offline-to-account migration.
    let bind = referenced(tag) || entity_nbt::owner_uuid(tag).is_none();
    if let Tag::Compound(map) = tag {
        if maxless {
            map.remove(&ORIGIN.into());
        }
        if bind {
            map.insert("Owner".into(), Tag::IntArray(owner.to_vec()));
        }
    }
}

/// Which players' files the games of one process are writing pearls into, and which are in the world.
/// A player is `online` from the pearl load of their join to the leave that asks the other games for their
/// pearls; a game does not file the pearls of an online player, they are in the world as they are. `filed` holds
/// the players whose file got pearls from another game since they left, which their join then reads again, as
/// it read the file before those pearls were in it. One lock for both: games take turns, each reading the file
/// the one before wrote. Keyed by the world's folder, as several worlds can open in one process.
#[derive(Default)]
struct PearlFiles {
    online: HashSet<(PathBuf, u128)>,
    filed: HashSet<(PathBuf, u128)>,
}

fn pearl_files() -> MutexGuard<'static, PearlFiles> {
    static FILES: LazyLock<Mutex<PearlFiles>> = LazyLock::new(Mutex::default);
    FILES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The ender pearls `owner` threw (`ThrownEnderpearl.registerToCurrentOwner`
/// names them by the owner's UUID).
fn thrown_by(owner: [i32; 4]) -> impl Fn(&Projectile) -> bool {
    move |p| matches!(p.kind, ProjectileKind::EnderPearl) && p.owner_uuid == Some(owner)
}

impl Game<'_> {
    /// `PlayerList.remove`'s ender pearls: `save(player)` writes each pearl the
    /// player threw, in every level, into their file (`ServerPlayer.saveEnderPearls`:
    /// `ender_pearls`, each with its `ender_pearl_dimension`), then each leaves its
    /// level (`setRemoved(UNLOADED_WITH_PLAYER)`, which its chunk does not save).
    /// Pearls from their file still waiting for a chunk go back into it.
    pub(super) fn take_ender_pearls(&mut self, guest: &mut Guest) {
        if !guest.placed || !guest.participates_in_player_simulation() {
            return;
        }
        let saved = self.take_pearls_of(playerdata::uuid_ints(guest.uuid));
        // `saveEnderPearls` writes the list only when the player has a pearl.
        store_pearls(guest, saved);
    }

    /// The pearls `owner` threw that this game holds, in every level it has open and still waiting for their
    /// chunks, saved as [`Self::take_ender_pearls`] does, and out of the world.
    fn take_pearls_of(&mut self, owner: [i32; 4]) -> Vec<Tag> {
        let mut saved = Vec::new();
        if let Some(host) = self.lan.as_mut() {
            let (theirs, others) = std::mem::take(&mut host.ender_pearls)
                .into_iter()
                .partition::<Vec<_>, _>(|w| w.owner == owner);
            host.ender_pearls = others;
            saved.extend(theirs.into_iter().map(WaitingPearl::into_saved));
        }
        let theirs = thrown_by(owner);
        let back = self.dim;
        let mut dims = Vec::new();
        if self.creatures.projectiles.iter().any(&theirs) {
            dims.push(back);
        }
        dims.extend(self.parked_levels_with_projectile(&theirs));
        for dim in dims {
            if dim != self.dim
                && let Err(e) = self.enter_level(dim)
            {
                log::error!("could not open {}: {e}", dim.id());
                continue;
            }
            saved.extend(self.take_ender_pearls_here(&theirs));
        }
        if self.dim != back
            && let Err(e) = self.enter_level(back)
        {
            log::error!("could not reopen {}: {e}", back.id());
        }
        saved
    }

    /// With regions on, the pearls a leaving player threw may be held by any game of the server: each of the
    /// others is asked, once the player's file is written, to put the ones it holds into it
    /// ([`Self::file_pearls_of`]) and take them out of its level. The player is no longer in the world from here,
    /// so a game that runs this after they joined again leaves their pearls where they are.
    pub(super) fn ask_other_games_for_pearls(&self, uuid: u128) {
        pearl_files()
            .online
            .remove(&(self.world_root.clone(), uuid));
        let tasks = std::sync::Arc::clone(&self.regions.tasks);
        let me = self.regions.link.as_ref().map_or(SERVER, |l| l.id);
        let mut games = tasks.live();
        if !games.contains(&SERVER) {
            games.push(SERVER);
        }
        for game in games.into_iter().filter(|&g| g != me) {
            tasks.region(game, move |w| w.file_pearls_of(uuid));
        }
    }

    /// The pearls of the player `uuid`, who has left, that this game holds go into the end of the `ender_pearls`
    /// of their file and out of the world. A file that does not read keeps them in it.
    pub(super) fn file_pearls_of(&mut self, uuid: u128) {
        let owner = playerdata::uuid_ints(uuid);
        let held = self
            .lan
            .as_ref()
            .is_some_and(|h| h.ender_pearls.iter().any(|w| w.owner == owner))
            || self.holds_pearl_of(&thrown_by(owner));
        if !held {
            return;
        }
        // Games take turns: each reads the file the one before wrote.
        let mut files = pearl_files();
        let key = (self.world_root.clone(), uuid);
        // They joined again before this ran: their pearls are theirs in the world, not in a file they have read.
        if files.online.contains(&key) {
            return;
        }
        let file = playerdata::path(&self.world_root, uuid);
        let Some(mut tag) = horizon_client::save::read_dat(&file) else {
            log::warn!(
                "{} does not read: its pearls stay in the world",
                file.display()
            );
            return;
        };
        let mut saved = self.take_pearls_of(owner);
        if saved.is_empty() {
            return;
        }
        if let Tag::Compound(map) = &mut tag {
            match map.get_mut(&PEARLS.into()) {
                Some(Tag::List(list)) => list.append(&mut saved),
                _ => {
                    map.insert(PEARLS.into(), Tag::List(std::mem::take(&mut saved)));
                }
            }
        }
        match horizon_client::save::write_dat(&file, tag) {
            Ok(()) => {
                files.filed.insert(key);
            }
            Err(e) => log::warn!("Horizon: {} is not saved: {e}", file.display()),
        }
    }

    /// Whether a pearl `theirs` matches is in a level this game has open.
    fn holds_pearl_of(&self, theirs: &impl Fn(&Projectile) -> bool) -> bool {
        self.creatures.projectiles.iter().any(theirs)
            || !self.parked_levels_with_projectile(theirs).is_empty()
    }

    /// The pearls `theirs` matches in the level in place, saved with their level
    /// (`Entity.save`, then `ender_pearl_dimension`) and removed from it.
    fn take_ender_pearls_here(&mut self, theirs: &impl Fn(&Projectile) -> bool) -> Vec<Tag> {
        let ids: Vec<u32> = self
            .creatures
            .projectiles
            .iter()
            .filter(|p| theirs(p))
            .map(|p| p.id)
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let mut saved = Vec::with_capacity(ids.len());
        let bindings = Bindings::new(self.maxless_frame(self.dim).map(|frame| (self.dim, frame)));
        for id in ids {
            let Some(i) = self.creatures.projectiles.iter().position(|p| p.id == id) else {
                continue;
            };
            let chunk = Self::chunk_of(self.creatures.projectiles[i].position);
            if let Some((_, mut tag)) = self.save_projectile(i, &HashSet::from([chunk])) {
                super::persist::write_attachments(&mut tag, id, &self.entity_attachments);
                let origin = self.maxless_frame(self.dim).map(|frame| {
                    entity_nbt::position(&tag)
                        .and_then(|pos| bindings.marker(self.dim, pos.y))
                        .unwrap_or_else(|| maxless::encode_y(&frame.origin))
                });
                saved.push(saved_pearl(tag, self.dim, origin));
            }
            self.remove_projectile(id);
        }
        saved
    }

    /// `ServerPlayer.loadAndSpawnEnderPearls`, after `placeNewPlayer`
    /// (`PrepareSpawnTask.Ready.spawn`): each pearl the player's file holds joins
    /// the level it names (`loadAndSpawnEnderPearl`). The list leaves the file:
    /// the pearls are in the world again, and the next save writes them anew.
    pub(super) fn load_and_spawn_ender_pearls(&mut self, conn: u32) {
        let Some(host) = self.lan.as_mut() else {
            return;
        };
        let Some(Some((uuid, pearls))) = host.hub.update_guest(conn, |g| {
            if !g.placed {
                return None;
            }
            let pearls = match &mut g.saved {
                Some(Tag::Compound(file)) => file.remove(&PEARLS.into()),
                _ => None,
            };
            Some((g.uuid, pearls))
        }) else {
            return;
        };
        let owner = playerdata::uuid_ints(uuid);
        // From here the player is in the world: a game that has not yet filed the pearls they left in it does
        // not, and the ones it filed after their file was read are in the file now, which is read again.
        let pearls = {
            let mut files = pearl_files();
            let key = (self.world_root.clone(), uuid);
            files.online.insert(key.clone());
            if files.filed.remove(&key) {
                horizon_client::save::read_dat(&playerdata::path(&self.world_root, uuid))
                    .and_then(|file| file.get(PEARLS).cloned())
                    .or(pearls)
            } else {
                pearls
            }
        };
        // `childrenListOrEmpty`: anything but a list holds no pearls.
        let Some(Tag::List(pearls)) = pearls else {
            return;
        };
        let mut bindings = self.pearl_bindings(pearls.iter());
        for pearl in pearls {
            self.load_and_spawn_ender_pearl(owner, pearl, &mut bindings);
        }
        self.mirror_waiting_maxless_pearls();
    }

    /// A sleeping window has no chunk to save its pearl. Keep an on-disk
    /// copy in the owner's autosaves for as long as the ticket is waiting.
    fn mirror_waiting_maxless_pearls(&mut self) {
        let Some(host) = &mut self.lan else { return };
        if self.level.maxless.is_none() && !host.ender_pearls.iter().any(|w| referenced(&w.tag)) {
            return;
        }
        let mut waiting: HashMap<_, Vec<_>> = HashMap::new();
        for pearl in &host.ender_pearls {
            if pearl.tag.get(ORIGIN).is_some() {
                waiting
                    .entry(pearl.owner)
                    .or_default()
                    .push(pearl.clone().into_saved());
            }
        }
        for i in 0..host.hub.guests.len() {
            let guest = &host.hub.guests[i];
            if !guest.placed {
                continue;
            }
            let saved = waiting.remove(&playerdata::uuid_ints(guest.uuid));
            let previous = guest.saved.as_ref().and_then(|f| f.get(PEARLS));
            if saved.is_some()
                || matches!(previous,
                Some(Tag::List(tags)) if tags.iter().any(|t| t.get(ORIGIN).is_some()))
            {
                host.hub
                    .guests
                    .update(i, |g| store_pearls(g, saved.unwrap_or_default()));
            }
        }
    }

    /// Called after publishing the new set of non-overlapping windows.
    /// A slot can be reused for a completely unrelated altitude, so even
    /// waiting pearls that kept the same dimension key need a new projection.
    pub(super) fn retarget_maxless_pearls(&mut self) {
        let Some(host) = &mut self.lan else { return };
        if !host
            .ender_pearls
            .iter()
            .any(|w| w.tag.get(ORIGIN).is_some())
        {
            return;
        }
        let (shifted, unchanged) = std::mem::take(&mut host.ender_pearls)
            .into_iter()
            .partition::<Vec<_>, _>(|w| w.tag.get(ORIGIN).is_some());
        host.ender_pearls = unchanged;
        let mut bindings = self.pearl_bindings(shifted.iter().map(|w| &w.tag));
        for pearl in shifted {
            self.load_and_spawn_ender_pearl(pearl.owner, pearl.into_saved(), &mut bindings);
        }
        self.mirror_waiting_maxless_pearls();
    }

    fn pearl_bindings<'a>(&self, mut tags: impl Iterator<Item = &'a Tag>) -> Bindings {
        let Some(main) = &self.level.maxless else {
            return Bindings::default();
        };
        if !tags.any(|tag| matches!(tag.get(ORIGIN), Some(Tag::Compound(_) | Tag::ByteArray(_)))) {
            return Bindings::default();
        }
        Bindings::new(
            std::iter::once((Dim::Overworld, main)).chain(
                self.levels
                    .maxless_windows
                    .iter()
                    .map(|(&dim, frame)| (dim, frame)),
            ),
        )
    }

    fn verify_pearl_prefix(&self, dim: Dim, key: &maxless::compact::Prefix, at: i32) -> bool {
        let (Some(frame), Some(save)) = (self.maxless_frame(dim), self.save_in(dim)) else {
            return false;
        };
        let Some(store) = save.maxless_store() else {
            return false;
        };
        match store.return_block(key) {
            Ok(block) => block == &frame.origin + at,
            Err(error) => {
                log::warn!("Horizon: keeping a Maxless pearl dormant: {error}");
                false
            }
        }
    }

    /// `ServerPlayer.loadAndSpawnEnderPearl`: the pearl loads into the level its
    /// `ender_pearl_dimension` names (`EntityType.loadEntityRecursive`, then
    /// `addWithUUID`), and `placeEnderPearlTicket` puts an `ENDER_PEARL` ticket of
    /// radius 2 on its chunk, so the chunk loads and ticks wherever it is. A pearl
    /// whose chunk is not loaded yet waits for it ([`WaitingPearl`]).
    fn load_and_spawn_ender_pearl(
        &mut self,
        owner: [i32; 4],
        mut tag: Tag,
        bindings: &mut Bindings,
    ) {
        // `read(ender_pearl_dimension)` empty: nothing loads, and nothing is said.
        let Some(Tag::String(id)) = tag.get(DIMENSION) else {
            return;
        };
        let id = id.to_string_lossy();
        // A resource location without a namespace is `minecraft`'s.
        let id = if id.contains(':') {
            id
        } else {
            format!("minecraft:{id}")
        };
        let compact = referenced(&tag);
        if compact
            || (id == Dim::Overworld.id()
                && tag.get(ORIGIN).is_some()
                && self.level.maxless.is_some())
        {
            let projected = if compact {
                // A missing or foreign binding must not fall through to
                // vanilla placement in the currently loaded Overworld.
                if id == Dim::Overworld.id()
                    && entity_nbt::kind(&tag).as_deref() == Some("minecraft:ender_pearl")
                {
                    bindings.project(&mut tag, |dim, key, at| {
                        self.verify_pearl_prefix(dim, key, at)
                    })
                } else {
                    None
                }
            } else {
                let windows = self
                    .level
                    .maxless
                    .iter()
                    .map(|frame| (Dim::Overworld, &frame.origin))
                    .chain(
                        self.levels
                            .maxless_windows
                            .iter()
                            .map(|(&dim, frame)| (dim, &frame.origin)),
                    );
                project_pearl(&mut tag, windows, bindings)
            };
            // Secondary slots are private and absent from the network level
            // registry. Resolve them only via the active Maxless frames.
            if let Some(dim) = projected {
                self.place_ender_pearl(owner, dim, tag);
            } else if let Some(host) = &mut self.lan
                && let Some(at) = entity_nbt::position(&tag)
            {
                host.ender_pearls.push(WaitingPearl {
                    owner,
                    dim: Dim::Overworld,
                    chunk: Self::chunk_of(at),
                    tag,
                });
            }
            return;
        }
        if let Tag::Compound(map) = &mut tag {
            map.remove(&DIMENSION.into());
        }
        if !self
            .lan
            .as_ref()
            .is_some_and(|host| host.hub.config.levels.has(&id))
        {
            log::warn!("Trying to load ender pearl without level ({id}) being loaded, skipping");
            return;
        }
        if entity_nbt::position(&tag).is_none() {
            log::warn!("Failed to spawn player ender pearl in level ({id}), skipping");
            return;
        }
        self.place_ender_pearl(owner, Dim::from_id(&id), tag);
    }

    /// The pearl `tag` of the player `owner` joins level `dim` in the game that owns its chunk
    /// (`tasks.owner`): with regions on, a region's ground is its game's, and this game is not always it.
    fn place_ender_pearl(&mut self, owner: [i32; 4], dim: Dim, tag: Tag) {
        let Some(at) = entity_nbt::position(&tag) else {
            return;
        };
        let chunk = Self::chunk_of(at);
        let owns = self.regions.tasks.owner(dim, chunk);
        let me = self.regions.link.as_ref().map_or(SERVER, |l| l.id);
        if owns != me {
            self.regions
                .tasks
                .region(owns, move |w| w.place_ender_pearl(owner, dim, tag));
            return;
        }
        let id = dim.id();
        let back = self.dim;
        if dim != back
            && let Err(e) = self.enter_level(dim)
        {
            log::error!("could not open {}: {e}", dim.id());
            return;
        }
        if self.dim == dim {
            if self.world.chunks.contains_key(&chunk) {
                if self.spawn_saved_ender_pearl(owner, chunk, tag, id) {
                    self.tickets.add_ender_pearl(chunk);
                }
            } else {
                self.tickets.add_ender_pearl(chunk);
                if let Some(host) = self.lan.as_mut() {
                    host.ender_pearls.push(WaitingPearl {
                        owner,
                        dim,
                        chunk,
                        tag,
                    });
                }
            }
        }
        if self.dim != back
            && let Err(e) = self.enter_level(back)
        {
            log::error!("could not reopen {}: {e}", back.id());
        }
    }

    /// The connection of the player in this game who threw the pearl `p`, when the pearl has no link to them: it
    /// joined from a chunk or a file before they joined this game (a login after the chunk loaded, a hand-off
    /// into this region), and the link `claim_owner` makes at load found no one.
    pub(in crate::game) fn pearl_thrower_here(&self, p: &Projectile) -> Option<u32> {
        if p.guest.is_some() || !matches!(p.kind, ProjectileKind::EnderPearl) {
            return None;
        }
        let owner = p.owner_uuid?;
        self.lan
            .as_ref()?
            .hub
            .guests
            .iter()
            .find(|g| g.placed && playerdata::uuid_ints(g.uuid) == owner)
            .map(|g| g.conn)
    }

    /// The waiting pearls of the level in place whose chunk has loaded join it,
    /// after the chunk's own entities.
    pub(super) fn land_waiting_ender_pearls(&mut self) {
        let Some(host) = self.lan.as_mut() else {
            return;
        };
        // Sleeping records have no ticket or current region. Only a window
        // assignment can wake them, so don't repartition them every tick.
        if host.ender_pearls.iter().all(WaitingPearl::deferred) {
            return;
        }
        let (dim, chunks) = (self.dim, &self.world.chunks);
        let (ready, waiting) = std::mem::take(&mut host.ender_pearls)
            .into_iter()
            .partition::<Vec<_>, _>(|w| {
                w.dim == dim && !w.deferred() && chunks.contains_key(&w.chunk)
            });
        host.ender_pearls = waiting;
        // A ticketed pearl whose chunk moved to another region waits there.
        // A dormant one has no region until its actual altitude is active.
        let me = self.regions.link.as_ref().map_or(SERVER, |l| l.id);
        let (kept, moved) = std::mem::take(&mut host.ender_pearls)
            .into_iter()
            .partition::<Vec<_>, _>(|w| {
                w.deferred() || self.regions.tasks.owner(w.dim, w.chunk) == me
            });
        if let Some(host) = self.lan.as_mut() {
            host.ender_pearls = kept;
        }
        for w in moved {
            let owns = self.regions.tasks.owner(w.dim, w.chunk);
            self.regions
                .tasks
                .region(owns, move |g| g.wait_for_ender_pearl(w));
        }
        let update = ready.iter().any(|w| w.tag.get(ORIGIN).is_some());
        for w in ready {
            self.spawn_saved_ender_pearl(w.owner, w.chunk, w.tag, dim.id());
        }
        if update {
            self.mirror_waiting_maxless_pearls();
        }
    }

    /// The waiting pearls `w`'s host shell holds, taken back into this game: each joins the game
    /// that owns its chunk ([`Self::place_ender_pearl`]), with its ticket, instead of riding the
    /// shell into the spares (or being forgotten with a watchdog-killed game). `w` keeps none.
    pub(super) fn take_waiting_pearls_back(&mut self, w: &mut Game<'_>) {
        let Some(host) = w.lan.as_mut() else {
            return;
        };
        let waiting = std::mem::take(&mut host.ender_pearls);
        if waiting.is_empty() {
            return;
        }
        let update = waiting.iter().any(|w| w.tag.get(ORIGIN).is_some());
        let mut bindings = self.pearl_bindings(waiting.iter().map(|w| &w.tag));
        for pearl in waiting {
            if pearl.tag.get(ORIGIN).is_some() {
                self.load_and_spawn_ender_pearl(pearl.owner, pearl.into_saved(), &mut bindings);
            } else {
                self.place_ender_pearl(pearl.owner, pearl.dim, pearl.tag);
            }
        }
        if update {
            self.mirror_waiting_maxless_pearls();
        }
    }

    /// A pearl another game waited with, handed over: it waits here for its chunk, with its ticket.
    fn wait_for_ender_pearl(&mut self, pearl: WaitingPearl) {
        self.tickets.add_ender_pearl(pearl.chunk);
        if let Some(host) = self.lan.as_mut() {
            host.ender_pearls.push(pearl);
        }
    }

    /// `ServerLevel.addWithUUID` of a pearl from a player's file: a UUID the level
    /// already has refuses it. Whether it joined.
    fn spawn_saved_ender_pearl(
        &mut self,
        owner: [i32; 4],
        chunk: (i32, i32),
        mut tag: Tag,
        level: &str,
    ) -> bool {
        if entity_nbt::uuid(&tag).is_some_and(|uuid| self.target_with_uuid(uuid).is_some()) {
            log::warn!("Failed to spawn player ender pearl in level ({level}), skipping");
            return false;
        }
        bind_thrower(&mut tag, owner, self.level.maxless.is_some());
        self.world.queue_entity_nbt(chunk, vec![tag]);
        self.spawn_loaded_entities();
        true
    }
}

#[cfg(test)]
mod maxless_tests {
    use super::*;
    use horizon_core::nbt::parse_snbt;

    fn pearl() -> Tag {
        parse_snbt(r#"{id:"minecraft:ender_pearl",Pos:[1d,72.125d,3d],Motion:[0d,-0.25d,0d],UUID:[I;1,2,3,4]}"#)
            .unwrap().0
    }

    fn slot() -> Dim {
        Dim::Extra(mod_api::__private::dimension_key("maxless:frame/7"))
    }

    fn waiting(dim: Dim, tag: &Tag) -> WaitingPearl {
        WaitingPearl {
            owner: [1, 2, 3, 4],
            dim,
            chunk: (0, 0),
            tag: tag.clone(),
        }
    }

    fn window(origin: BigInt) -> maxless::Window {
        maxless::Window {
            world_id: [19; 16],
            origin,
            spawn_origin: BigInt::ZERO,
            settings: Default::default(),
        }
    }

    fn at(bindings: &Bindings, y: f64) -> Tag {
        let mut tag = pearl();
        let Some(Tag::List(pos)) = tag.get_mut("Pos") else {
            panic!()
        };
        pos[1] = Tag::Double(y.to_bits());
        let marker = bindings.marker(slot(), y).unwrap();
        saved_pearl(tag, slot(), Some(marker))
    }

    #[test]
    fn maxless_pearl_stack_fits_one_player_file_at_the_signed_budget() {
        use horizon_core::nbt::{Limits, NamedTag, read_named, write_named};
        let high = BigInt::from(1u8) << (maxless::ADDRESS_BYTES * 8 - 2);
        let frame = window(high);
        let mut bindings = Bindings::new([(slot(), &frame)]);
        let pearls = (0..32)
            .map(|i| at(&bindings, f64::from(i) + 0.125))
            .collect();
        let file = NamedTag {
            name: "".into(),
            tag: Tag::compound([(PEARLS, Tag::List(pearls))]),
        };
        let bytes = write_named(&file, Limits::saved()).unwrap();
        assert!(bytes.len() < 16 * 1024, "{} bytes", bytes.len());
        let (mut decoded, _) = read_named(&bytes, Limits::saved()).unwrap();
        let Some(Tag::List(tags)) = decoded.tag.get_mut(PEARLS) else {
            panic!()
        };
        assert_eq!(tags.len(), 32);
        let mut checks = 0;
        for (i, tag) in tags.iter_mut().enumerate() {
            let dim = bindings.project(tag, |dim, prefix, offset| {
                checks += 1;
                assert_eq!(dim, slot());
                maxless::compact::Prefix::for_block(&(&frame.origin + offset)) == Some(*prefix)
            });
            assert_eq!(dim, Some(slot()));
            assert_eq!(entity_nbt::position(tag).unwrap().y, i as f64 + 0.125);
        }
        assert_eq!(checks, 1, "one authoritative lookup for the whole interval");
    }

    #[test]
    fn maxless_pearl_refs_cross_signed_intervals_and_reused_slots_exactly() {
        let high = BigInt::from(1u8) << 40_000usize;
        for origin in [high.clone(), -high] {
            let original = window(origin);
            let opposite = window(-&original.origin);
            let next_interval = window(&original.origin + 65_536i32);
            let mut source = Bindings::new([(slot(), &original)]);
            let mut away = Bindings::new([(slot(), &opposite), (Dim::Overworld, &next_interval)]);
            for y in [-192.0, -0.125, 0.125, 447.875] {
                let mut tag = at(&source, y);
                let before = tag.clone();
                assert_eq!(
                    away.project(&mut tag, |_, _, _| panic!("unrelated lookup")),
                    None
                );
                assert_eq!(waiting(Dim::Overworld, &tag).into_saved(), before);

                let delta = if y < 0.0 { -128i32 } else { 128 };
                let rebased = window(&original.origin + delta);
                let mut active = Bindings::new([(slot(), &opposite), (Dim::Overworld, &rebased)]);
                assert_eq!(
                    active.project(&mut tag, |dim, key, at| {
                        assert_eq!(dim, Dim::Overworld);
                        maxless::compact::Prefix::for_block(&(&rebased.origin + at)) == Some(*key)
                    }),
                    Some(Dim::Overworld)
                );
                assert_eq!(entity_nbt::position(&tag).unwrap().y, y - f64::from(delta));
                assert_eq!(tag.get(ORIGIN), before.get(ORIGIN));
                let ticket = waiting(Dim::Overworld, &tag);
                assert!(!ticket.deferred());
                tag = ticket.into_saved();
                assert_eq!(source.project(&mut tag, |_, _, _| true), Some(slot()));
                assert_eq!(waiting(slot(), &tag).into_saved(), before);
            }
        }
    }

    #[test]
    fn maxless_pearl_missing_foreign_or_damaged_binding_stays_asleep() {
        let mut frame = window(BigInt::from(1u8) << 40_000usize);
        let mut active = Bindings::new([(slot(), &frame)]);
        let original = at(&active, 72.125);
        let mut no_writer = Bindings::default();
        let mut tag = original.clone();
        assert_eq!(no_writer.project(&mut tag, |_, _, _| unreachable!()), None);
        assert_eq!(active.project(&mut tag, |_, _, _| false), None);
        assert!(waiting(slot(), &tag).deferred());
        assert_eq!(tag, original);
        frame.world_id[0] ^= 1;
        let mut foreign = Bindings::new([(slot(), &frame)]);
        assert_eq!(foreign.project(&mut tag, |_, _, _| unreachable!()), None);
        assert_eq!(tag, original);
        frame.world_id[0] ^= 1;
        let mut reopened = Bindings::new([(slot(), &frame)]);
        let mut absent = original.clone();
        *absent.get_mut(ORIGIN).unwrap() = Tag::Compound(Default::default());
        assert_eq!(
            reopened.project(&mut absent, |_, _, _| unreachable!()),
            None
        );
        let mut moved = original.clone();
        let Some(Tag::List(pos)) = moved.get_mut("Pos") else {
            panic!()
        };
        pos[1] = Tag::Double(73.125_f64.to_bits());
        assert_eq!(reopened.project(&mut moved, |_, _, _| unreachable!()), None);
        for index in [0, 16, 48, 50] {
            let mut damaged = original.clone();
            let Some(Tag::ByteArray(bytes)) = damaged.get_mut(ORIGIN).unwrap().get_mut("BlockV1")
            else {
                panic!()
            };
            bytes[index] ^= 1;
            let saved = damaged.clone();
            assert_eq!(
                reopened.project(&mut damaged, |_, _, _| unreachable!()),
                None
            );
            assert_eq!(waiting(slot(), &damaged).into_saved(), saved);
        }
        assert_eq!(reopened.project(&mut tag, |_, _, _| true), Some(slot()));
    }

    #[test]
    fn maxless_pearl_inline_threshold_and_sub_block_rounding_keep_the_right_block() {
        use maxless::compact::{INLINE_BYTES, Prefix};
        let boundary = BigInt::from(1u8) << (INLINE_BYTES * 8 - 1);
        for origin in [boundary.clone(), -boundary] {
            let frame = window(origin);
            let mut bindings = Bindings::new([(slot(), &frame)]);
            for y in [-192.0_f64, -0.125, 0.125, 447.875] {
                let block = &frame.origin + y.floor() as i32;
                assert_eq!(
                    bindings.marker(slot(), y).is_some(),
                    Prefix::for_block(&block).is_some()
                );
                if bindings.marker(slot(), y).is_some() {
                    let mut saved = at(&bindings, y);
                    assert_eq!(bindings.project(&mut saved, |_, _, _| true), Some(slot()));
                    assert_eq!(entity_nbt::position(&saved).unwrap().y, y);
                }
            }
        }

        let frame = window(BigInt::from(1u8) << 40_000usize);
        let mut before = Bindings::new([(slot(), &frame)]);
        let mut tag = at(&before, -f64::EPSILON);
        let lower = window(&frame.origin - 128i32);
        let mut after = Bindings::new([(slot(), &lower)]);
        assert_eq!(after.project(&mut tag, |_, _, _| true), Some(slot()));
        assert_eq!(entity_nbt::position(&tag).unwrap().y.floor(), 127.0);
        let mut ticket = waiting(slot(), &tag).into_saved();
        assert_eq!(before.project(&mut ticket, |_, _, _| true), Some(slot()));
        assert_eq!(entity_nbt::position(&ticket).unwrap().y.floor(), -1.0);
    }

    #[test]
    fn maxless_pearl_reference_cannot_redirect_the_thrower_to_another_profile() {
        let frame = window(BigInt::from(1u8) << 40_000usize);
        let mut current = Bindings::new([(slot(), &frame)]);
        let mut tag = at(&current, 72.125);
        let owner = [11, 12, 13, 14];
        let stale = [21, 22, 23, 24];
        let Tag::Compound(map) = &mut tag else {
            panic!()
        };
        map.insert("Owner".into(), Tag::IntArray(stale.to_vec()));
        assert_eq!(current.project(&mut tag, |_, _, _| true), Some(slot()));
        bind_thrower(&mut tag, owner, true);
        assert_eq!(entity_nbt::owner_uuid(&tag), Some(owner));
        assert!(tag.get(ORIGIN).is_none());
        assert!(tag.get(DIMENSION).is_none());

        let mut vanilla = pearl();
        bind_thrower(&mut vanilla, stale, false);
        bind_thrower(&mut vanilla, owner, false);
        assert_eq!(entity_nbt::owner_uuid(&vanilla), Some(stale));
    }

    #[test]
    fn maxless_pearl_old_binary_origin_converts_only_after_projection() {
        let high = BigInt::from(1u8) << 40_000usize;
        let frame = window(&high + 128i32);
        let bindings = Bindings::new([(slot(), &frame)]);
        let mut tag = saved_pearl(pearl(), slot(), Some(maxless::encode_y(&high)));
        assert!(matches!(tag.get(ORIGIN), Some(Tag::ByteArray(_))));
        let saved = tag.clone();
        assert_eq!(
            project_pearl(&mut tag, [(slot(), &BigInt::ZERO)], &bindings),
            None
        );
        assert_eq!(tag, saved);
        assert_eq!(
            project_pearl(&mut tag, [(slot(), &frame.origin)], &bindings),
            Some(slot())
        );
        assert!(referenced(&tag));
        assert_eq!(entity_nbt::position(&tag).unwrap().y, -55.875);
    }

    #[test]
    fn a_secondary_pearl_survives_a_reused_slot_and_pending_logouts() {
        let high = BigInt::from(1) << 330usize;
        let bindings = Bindings::default();
        let mut file = saved_pearl(pearl(), slot(), Some(maxless::encode_y(&high)));
        assert_eq!(
            file.get(DIMENSION),
            Some(&Tag::String("minecraft:overworld".into()))
        );
        let original = file.clone();
        let far = -&high;
        let zero = BigInt::ZERO;
        assert_eq!(
            project_pearl(
                &mut file,
                [(slot(), &far), (Dim::Overworld, &zero)],
                &bindings
            ),
            None
        );
        let sleeping = waiting(Dim::Overworld, &file);
        assert!(sleeping.deferred());
        file = sleeping.into_saved();
        assert_eq!(file, original);

        let next = &high + 128;
        assert_eq!(
            project_pearl(
                &mut file,
                [(Dim::Overworld, &zero), (slot(), &next)],
                &bindings
            ),
            Some(slot())
        );
        assert_eq!(entity_nbt::position(&file).unwrap().y, -55.875);
        let ticketed = waiting(slot(), &file);
        assert!(!ticketed.deferred());
        file = ticketed.into_saved();
        assert_eq!(
            project_pearl(&mut file, [(Dim::Overworld, &high)], &bindings),
            Some(Dim::Overworld)
        );
        assert_eq!(waiting(Dim::Overworld, &file).into_saved(), original);
    }

    #[test]
    fn slot_edges_have_one_owner_and_vanilla_pearls_keep_their_dimension() {
        let mut tag = pearl();
        if let Some(Tag::List(pos)) = tag.get_mut("Pos") {
            pos[1] = Tag::Double(448.0_f64.to_bits());
        }
        let zero = BigInt::ZERO;
        let next = BigInt::from(640);
        let mut file = saved_pearl(tag, Dim::Overworld, Some(maxless::encode_y(&zero)));
        assert_eq!(
            project_pearl(
                &mut file,
                [(Dim::Overworld, &zero), (slot(), &next)],
                &Bindings::default()
            ),
            Some(slot())
        );
        assert_eq!(entity_nbt::position(&file).unwrap().y, -192.0);
        let vanilla = saved_pearl(pearl(), Dim::End, None);
        assert_eq!(
            vanilla.get(DIMENSION),
            Some(&Tag::String("minecraft:the_end".into()))
        );
        assert!(vanilla.get(ORIGIN).is_none());
    }
}
