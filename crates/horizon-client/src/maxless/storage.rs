//! Disk records for an active Maxless window.
//!
//! A window owns forty native sections. The database groups eight into
//! each page, keyed by its signed absolute bottom. A normal stride keeps
//! four pages. An offset writer can share an edge page with a neighbor.
//! SaveDir is still responsible for pending writes and the lifetime of its
//! snapshots. Flush the old window before admitting another writer to its slabs.
use super::{SHAPE, SLAB_HEIGHT as HEIGHT, SLABS as COUNT, Window, terrain::Terrain};
use crate::{
    Result,
    chunk::{Chunk, Light, Section},
    light::LightTables,
    save::{self, Backend, BackendChunk, BackendContext, BackendRecord},
};
use horizon_core::nbt::{self, Limits, NamedTag};
use horizon_world::registry::BlockRegistry;
use num_bigint::BigInt;
use rusqlite::{Connection, OpenFlags, params};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

mod address;
mod adjacent;
mod events;
pub use events::BlockEvents;
#[cfg(test)]
mod native_tests;
mod observer;
mod page;
mod raids;
mod slabs;
mod sparse;
mod writer;
pub use slabs::{rebase_vehicle, shift_entity};
#[cfg(test)]
mod tests;

// Page checksums belong to their codec. Updating the database's reader
// requirements must never reinterpret an existing page.
const PAGE_FORMAT: i32 = 6;
const FORMAT: i32 = 7;
// Announce the new feature only when the first short prefix is installed.
// A v7 reader must reject the store before looking up a key in the raw form.
const SPARSE_FORMAT: i32 = 8;
const ADD_LOOKUP: &str =
    "ALTER TABLE prefixes ADD COLUMN digest BLOB CHECK(digest IS NULL OR length(digest)=32);
     CREATE UNIQUE INDEX returns_by_digest ON prefixes(digest) WHERE digest IS NOT NULL;";
const APPLICATION: i32 = i32::from_be_bytes(*b"HMX1");
const DIRECTORY: &str = "maxless";
const FILE: &str = "terrain.sqlite3";
const BOTTOM: i32 = SHAPE.min_y;
const TOP: i32 = BOTTOM + SHAPE.height;
const _: () = {
    assert!(BOTTOM % 16 == 0 && HEIGHT > 0 && HEIGHT % 16 == 0);
    assert!(COUNT <= 256 && SHAPE.height == HEIGHT * COUNT as i32);
};
type Parts<T> = [Option<T>; COUNT];
type Encoded = Parts<(usize, Vec<u8>)>;
type Coord = (i32, i32);
type Overrides = Vec<(i32, Arc<Section>)>;
type Restore = dyn Fn(&mut Chunk, [bool; COUNT], Overrides) -> Result<()> + Send + Sync;

fn empty_column(x: i32, z: i32) -> Chunk {
    Chunk::with_layout(x, z, SHAPE.column())
}

enum Projection<'a> {
    Records,
    Terrain(&'a BlockRegistry),
    Sky(&'a BlockRegistry),
}

/// The source slot is recorded with each NBT fragment. Coordinates remain
/// untouched during a save, including the fractional position of entities.
struct Fragment {
    source: usize,
    root: NamedTag,
}

pub struct Store {
    /// Physical page addresses covering the window and its overhead light probes.
    keys: Vec<address::Key>,
    owner: BigInt,
    item_prefixes: OnceLock<super::compact::FramePrefixes>,
    phase: usize,
    sky_end: i32,
    // Maxless pages omit transient light. A coarse view still needs the
    // owning sky and the registry's emission for each saved material.
    far_light: Option<(super::terrain::FarSky, Arc<LightTables>)>,
    // Drop the reader first so the writer protects the last close.
    reader: Mutex<Connection>,
    writer: writer::Writer,
    observer: observer::Observer,
    failure: OnceLock<String>,
    restore: Box<Restore>,
}

#[cfg(test)]
fn fill_missing(
    chunk: &mut Chunk,
    missing: [bool; COUNT],
    generate: impl FnOnce(i32, i32) -> Chunk,
) -> Result<()> {
    if !missing.contains(&true) {
        return Ok(());
    }
    let generated = generate(chunk.x, chunk.z);
    if generated.sections.len() != COUNT {
        return Err("unexpected Maxless terrain height".into());
    }
    if missing.iter().all(|m| *m) {
        *chunk = generated;
        return Ok(());
    }
    // A freshly decoded chunk has no cached height data. Copy only
    // the missing sections, including their biomes. A saved air
    // section is an edit in its own right.
    for (index, section) in generated.sections.into_iter().enumerate() {
        if missing[index] {
            chunk.sections[index] = section;
        }
    }
    Ok(())
}

fn connect(path: &Path) -> Result<Connection> {
    // Never let SQLite recreate a missing database during a world open.
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA synchronous = FULL;")?;
    Ok(db)
}

/// The exact generator recipe belongs to the stored blocks. Position and
/// spawn can change independently, but replacing the seed, the world ID or
/// any part of the generator must never combine two incompatible terrains.
fn identity(seed: i64, window: &Window) -> Result<Vec<u8>> {
    let recipe = Window {
        world_id: window.world_id,
        origin: BigInt::ZERO,
        spawn_origin: BigInt::ZERO,
        settings: window.settings.clone(),
    };
    let tag = nbt::Tag::compound([
        ("DataVersion", nbt::Tag::Int(horizon_world::DATA_VERSION)),
        ("MinY", nbt::Tag::Int(BOTTOM)),
        ("Height", nbt::Tag::Int(SHAPE.height)),
        ("SlabHeight", nbt::Tag::Int(HEIGHT)),
        ("Seed", nbt::Tag::Long(seed)),
        ("Recipe", recipe.to_tag()),
    ]);
    Ok(nbt::write_named(
        &NamedTag {
            name: "".into(),
            tag,
        },
        Limits::saved(),
    )?)
}

fn verified_connection(path: &Path, expected: &[u8]) -> Result<Connection> {
    let db = connect(path)?;
    verify_database(&db, path, expected)?;
    Ok(db)
}

fn verify_database(db: &Connection, path: &Path, expected: &[u8]) -> Result<()> {
    let application: i32 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if application == APPLICATION && version == 2 {
        return Err("Maxless storage v2 cannot open in the 640-block build. Use the matching build or create a new world.".into());
    }
    if application == APPLICATION && version == 3 {
        return Err("Maxless storage v3 uses eight-section records. Use the matching build or create a new world.".into());
    }
    let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if application != APPLICATION || !matches!(version, 6 | FORMAT | SPARSE_FORMAT) || mode != "wal"
    {
        return Err(format!("unsupported or damaged Maxless store at {}", path.display()).into());
    }
    verify_stored_identity(db, expected)?;
    db.prepare("SELECT kind, bottom, x, z, payload FROM slabs LIMIT 0")?;
    db.prepare("SELECT id, prefix, crc FROM prefixes LIMIT 0")?;
    if matches!(version, FORMAT | SPARSE_FORMAT) {
        verify_lookup(db)?;
    }
    Ok(())
}

fn verify_lookup(db: &Connection) -> Result<()> {
    db.prepare(
        "SELECT id, prefix, crc FROM prefixes INDEXED BY returns_by_digest WHERE digest=?1",
    )?;
    Ok(())
}

/// Only opening the first live writer may upgrade a compatible v6 world.
/// Probes, world lists, failed identity matches and damaged files stay read-only.
fn prepare_writer(db: &mut Connection, seed: i64, window: &Window) -> Result<()> {
    let version = |db: &Connection| db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0));
    match version(db)? {
        SPARSE_FORMAT => return Ok(()),
        FORMAT if !address::missing_legacy_digest(db)? => return Ok(()),
        _ => {}
    }
    let tx = writer::begin(db)?;
    verify_identity(&tx, seed, window)?;
    match version(&tx)? {
        6 => {
            address::verify_legacy(&tx)?;
            tx.execute_batch(ADD_LOOKUP)?;
            tx.pragma_update(None, "user_version", FORMAT)?;
        }
        FORMAT | SPARSE_FORMAT => (),
        _ => return Err("Maxless store changed during open".into()),
    }
    verify_lookup(&tx)?;
    address::backfill_legacy(&tx)?;
    tx.commit()?;
    Ok(())
}

fn verify_identity(db: &Connection, seed: i64, window: &Window) -> Result<()> {
    verify_stored_identity(db, &identity(seed, window)?)
}

fn verify_stored_identity(db: &Connection, expected: &[u8]) -> Result<()> {
    let matches: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM world WHERE id=1 AND identity=?1)",
        [expected],
        |row| row.get(0),
    )?;
    if !matches {
        return Err("Maxless world ID, seed, version or generator mismatch. Restore the complete world from backup.".into());
    }
    Ok(())
}

#[cfg(test)]
fn test_window(origin: BigInt) -> Window {
    Window {
        world_id: [0x42; 16],
        origin,
        spawn_origin: BigInt::ZERO,
        settings: Default::default(),
    }
}

#[cfg(test)]
fn create_test_store(root: &Path) -> Result<()> {
    Store::create(root, 0, &test_window(BigInt::ZERO))
}

impl Store {
    /// Called once, before publishing the metadata of a new world. A second
    /// create, including on an unknown or damaged file, must never overwrite it.
    pub fn create(world_root: &Path, seed: i64, window: &Window) -> Result<()> {
        let identity = identity(seed, window)?;
        let dir = world_root.join(DIRECTORY);
        fs::create_dir_all(&dir)?;
        let path = std::path::absolute(dir.join(FILE))?;
        let queue = writer::queue(&path);
        let _turn = writer::turn(&queue);
        fs::File::create_new(&path)?;
        let mut db = connect(&path)?;
        let mode: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if mode != "wal" {
            return Err("Maxless requires SQLite WAL support".into());
        }
        let tx = writer::begin(&mut db)?;
        // Keep the composite index separate. Multi-kilobyte terrain payloads
        // easily overflow index pages in a WITHOUT ROWID table.
        tx.execute_batch(
            "CREATE TABLE slabs (
                kind TEXT NOT NULL CHECK(kind IN ('region','entities','poi','raids')),
                bottom BLOB NOT NULL CHECK(length(bottom) BETWEEN 1 AND 32),
                x INTEGER NOT NULL,
                z INTEGER NOT NULL,
                payload BLOB NOT NULL,
                PRIMARY KEY(kind, bottom, x, z)
             ) STRICT;
             CREATE TABLE prefixes (
                id INTEGER PRIMARY KEY CHECK(id>0),
                prefix BLOB NOT NULL UNIQUE,
                crc INTEGER NOT NULL
             ) STRICT;
             CREATE TABLE world (
                id INTEGER PRIMARY KEY CHECK(id=1),
                identity BLOB NOT NULL
             ) STRICT;",
        )?;
        tx.execute_batch(ADD_LOOKUP)?;
        tx.execute("INSERT INTO world VALUES (1,?1)", [identity])?;
        tx.pragma_update(None, "application_id", APPLICATION)?;
        tx.pragma_update(None, "user_version", FORMAT)?;
        tx.commit()?;
        Ok(())
    }

    /// Validate on world entry even when the Overworld hasn't opened yet.
    pub fn verify_world(world_root: &Path, seed: i64, window: &Window) -> Result<()> {
        let path = std::path::absolute(world_root.join(DIRECTORY).join(FILE))?;
        let expected = identity(seed, window)?;
        let queue = writer::queue(&path);
        let _turn = writer::turn(&queue);
        verified_connection(&path, &expected).map(drop)
    }

    pub fn open(
        world_root: &Path,
        seed: i64,
        window: &Window,
        terrain: Arc<Terrain>,
        tables: Arc<LightTables>,
        properties: crate::assets::Properties,
    ) -> Result<Self> {
        let far_light = (terrain.far_sky, Arc::clone(&tables));
        let mut store = Self::with_loader(
            world_root,
            seed,
            window,
            terrain.sky_probe_end(),
            move |chunk, missing, above| {
                terrain.fill_missing_slabs(chunk, missing);
                terrain.attach_sky_with(chunk, &tables, above, |state| {
                    use horizon_world::{
                        heightmap::HeightmapType, registry::BlockStateId,
                        worldgen::terrain::TerrainBlockStates,
                    };
                    HeightmapType::MotionBlocking
                        .is_opaque(properties.heightmap_state(BlockStateId(state)))
                });
                Ok(())
            },
        )?;
        store.far_light = Some(far_light);
        Ok(store)
    }

    pub(crate) fn far_light(&self) -> Option<(super::terrain::FarSky, &LightTables)> {
        self.far_light
            .as_ref()
            .map(|(sky, blocks)| (*sky, blocks.as_ref()))
    }

    #[cfg(test)]
    fn with_generator(
        world_root: &Path,
        origin: BigInt,
        generate: impl Fn(i32, i32) -> Chunk + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::with_loader(
            world_root,
            0,
            &test_window(origin),
            TOP - 1,
            move |chunk, missing, _| fill_missing(chunk, missing, &generate),
        )
    }

    fn with_loader(
        world_root: &Path,
        seed: i64,
        window: &Window,
        sky_end: i32,
        restore: impl Fn(&mut Chunk, [bool; COUNT], Overrides) -> Result<()> + Send + Sync + 'static,
    ) -> Result<Self> {
        let origin = &window.origin;
        super::check_frame(origin)?;
        let path = std::path::absolute(world_root.join(DIRECTORY).join(FILE))?;
        let expected = identity(seed, window)?;
        let queue = writer::queue(&path);
        let turn = writer::turn(&queue);
        let mut writer = verified_connection(&path, &expected)?;
        prepare_writer(&mut writer, seed, window)?;
        // Bind these BigInts once per window. The reader needs only the
        // active slots and the short interval to the next daylight plane.
        // This temporary table has no rows for old windows or distant worlds.
        // A normal stride starts at bit 0. Section-aligned windows
        // shifted by 16..112 start at bits 1..7, also at negative Y.
        let phase = usize::from((super::compact::low16(origin) >> 4) & 7);
        let base = BOTTOM - phase as i32 * HEIGHT;
        let keys = {
            let mut bind = address::writer(&mut writer, origin);
            let pages = (base..=sky_end.max(TOP - 1))
                .step_by(page::SPAN)
                .map(&mut bind)
                .collect::<Result<Vec<_>>>()?;
            // A page bottom can be 64 blocks below a prefix boundary.
            // The next physical page covers any first-page carry. Bind
            // the final partial interval for copied return addresses.
            if origin.bits() >= (super::compact::INLINE_BYTES * 8 - 1) as u64 {
                bind(TOP - 1)?;
            }
            pages
        };
        let reader = verified_connection(&path, &expected)?;
        reader.execute_batch(
            "CREATE TEMP TABLE frame (slot INTEGER PRIMARY KEY, bottom BLOB NOT NULL, live INTEGER NOT NULL)",
        )?;
        {
            let mut add = reader.prepare("INSERT INTO frame VALUES (?1,?2,?3)")?;
            for (i, bottom) in keys.iter().enumerate() {
                let live = page::mask((i * page::WIDTH) as i32 - phase as i32);
                add.execute(params![i as i64, bottom.stored(), live])?;
            }
        }
        reader.execute_batch("PRAGMA query_only = ON")?;
        drop(turn);
        Ok(Self {
            keys,
            owner: origin.clone(),
            item_prefixes: OnceLock::new(),
            phase,
            sky_end,
            far_light: None,
            reader: Mutex::new(reader),
            writer: writer::Writer::new(queue, writer),
            observer: observer::Observer::new(path, expected),
            failure: OnceLock::new(),
            restore: Box::new(restore),
        })
    }

    /// The writer and its absolute origin share one lifetime, including when parked.
    pub fn item_projection(&self) -> super::compact::Projection<'_> {
        super::compact::Projection::cached(&self.owner, &self.item_prefixes)
    }

    pub fn return_block(&self, address: &super::compact::Prefix) -> Result<BigInt> {
        self.check()?;
        let db = self.reader.lock().map_err(|_| "Maxless reader poisoned")?;
        address::resolve(&db, address)
    }

    fn page_count(&self) -> usize {
        (COUNT + self.phase).div_ceil(page::WIDTH)
    }

    fn first(&self, page: usize) -> i32 {
        (page * page::WIDTH) as i32 - self.phase as i32
    }

    /// Possible terrain in a far tile of up to 16 × 16 chunks. Each X
    /// holds one bit per Z. Include every page the full load could read,
    /// even a roof above this window or a partially overlapping edge.
    /// Only absence is conclusive. Callers still load and verify each hit
    /// as usual, and fall back to ordinary reads on any error.
    pub(crate) fn lod_coverage(&self, x: i32, z: i32, width: i32) -> Result<[u16; 16]> {
        self.check()?;
        if !(1..=16).contains(&width) {
            return Err("invalid Maxless tile width".into());
        }
        let db = self.reader.lock().map_err(|_| "Maxless reader poisoned")?;
        // Bind each X exactly, so (kind, bottom, x, z) bounds both axes.
        // A range on X would also scan every distant Z at the intervening Xs.
        let mut query = db.prepare_cached(
            "WITH dx(i) AS (VALUES (0),(1),(2),(3),(4),(5),(6),(7),
                                   (8),(9),(10),(11),(12),(13),(14),(15))
             SELECT dx.i, s.z-?3 FROM dx CROSS JOIN frame AS f CROSS JOIN slabs AS s
             WHERE dx.i<?1 AND s.kind='region' AND s.bottom=f.bottom
             AND s.x=?2+dx.i AND s.z>=?3 AND s.z<?3+?1",
        )?;
        let mut rows = query.query(params![width, x, z])?;
        let mut covered = [0u16; 16];
        while let Some(row) = rows.next()? {
            let dx = usize::from(row.get::<_, u8>(0)?);
            let dz: u8 = row.get(1)?;
            covered[dx] |= 1 << dz;
        }
        Ok(covered)
    }

    /// A requested save can still be declined before we hand off any dirty
    /// records. Drop the empty transaction before the worker needs its turn.
    /// This cannot reserve a later write against another process. Once the
    /// save starts, failed writes still retire the backend.
    pub fn admit_manual_save(&self) -> Result<()> {
        let _turn = writer::turn(&self.writer.queue);
        let available = self.guard(|| {
            let mut db = self.writer.lock().map_err(|_| "Maxless writer poisoned")?;
            match writer::begin(&mut db) {
                Ok(tx) => {
                    tx.rollback()?;
                    Ok(true)
                }
                Err(e) if writer::busy(&e) => Ok(false),
                Err(e) => Err(e.into()),
            }
        })?;
        if !available {
            return Err("Maxless terrain database is busy. Save did not start. Try again.".into());
        }
        Ok(())
    }

    pub fn sky_probe_end(&self) -> i32 {
        self.sky_end
    }

    /// Reproject just a receiver's daylight. Resident or queued sections of an
    /// upper owner supersede complete saved sections, including excavated air.
    pub fn project_sky(
        &self,
        key: (i32, i32),
        registry: &BlockRegistry,
        live: Vec<(i32, Arc<Section>)>,
    ) -> Result<Arc<crate::chunk::sky_frame::SkyFrame>> {
        self.guard(|| {
            let (_, mut sections) = self.read("region", key, Projection::Sky(registry))?;
            sections.extend(live);
            let mut scratch = empty_column(key.0, key.1);
            (self.restore)(&mut scratch, [false; COUNT], sections)?;
            scratch
                .sky_frame
                .ok_or_else(|| "missing Maxless daylight boundary".into())
        })
    }

    /// A pending SaveDir snapshot already holds the authoritative blocks.
    /// Only the daylight boundary must come from the surrounding world.
    pub fn attach_to_pending(&self, chunk: &mut Chunk, ctx: &BackendContext<'_>) -> Result<()> {
        self.guard(|| {
            if ctx.shape != SHAPE || chunk.layout() != SHAPE.column() {
                return Err("invalid pending Maxless layout".into());
            }
            let (_, above) =
                self.read("region", (chunk.x, chunk.z), Projection::Sky(ctx.registry))?;
            chunk.lit = false;
            chunk.light_loaded = false;
            for section in &mut chunk.sections {
                if !matches!(section.light, Light::Uniform(0xf0)) {
                    Arc::make_mut(section).light = Light::Uniform(0xf0);
                }
            }
            (self.restore)(chunk, [false; COUNT], above)
        })
    }

    fn check(&self) -> Result<()> {
        match self.failure.get() {
            Some(message) => Err(message.clone().into()),
            None => Ok(()),
        }
    }

    // Retire a failed backend. In particular a failed read must never turn
    // into generated terrain subsequently saved on top of a player's build.
    fn guard<T>(&self, op: impl FnOnce() -> Result<T>) -> Result<T> {
        self.check()?;
        op().inspect_err(|error| {
            self.failure
                .get_or_init(|| format!("Maxless storage error: {error}"));
        })
    }

    fn read(
        &self,
        folder: &str,
        key: Coord,
        projection: Projection<'_>,
    ) -> Result<(Parts<Fragment>, Overrides)> {
        let mut parts: Parts<Fragment> = std::array::from_fn(|_| None);
        let mut above = Vec::new();
        let first_sky = (COUNT + self.phase) / page::WIDTH;
        let include_live = !matches!(projection, Projection::Sky(_));
        let (range, registry) = match projection {
            Projection::Records => (0..self.page_count(), None),
            Projection::Terrain(registry) => (0..self.keys.len(), Some(registry)),
            Projection::Sky(registry) => (first_sky..self.keys.len(), Some(registry)),
        };
        if range.is_empty() || (!include_live && self.sky_end < TOP) {
            return Ok((parts, above));
        }
        let mut decode = |slot: usize, data: &[u8]| -> Result<()> {
            let bottom = self.keys.get(slot).ok_or("invalid Maxless page index")?;
            page::visit(folder, key, bottom, data, |n, source, raw| {
                let index = self.first(slot) + n as i32;
                if include_live && (0..COUNT as i32).contains(&index) {
                    parts[index as usize] = Some(page::decode_record(source, raw)?);
                } else if index >= COUNT as i32
                    && let Some(registry) = registry
                {
                    let y = BOTTOM + index * HEIGHT;
                    if y <= self.sky_end {
                        let fragment = page::decode_record(source, raw)?;
                        slabs::sky_sections(key, fragment, y, self.sky_end, registry, &mut above)?;
                    }
                }
                Ok(())
            })
        };
        let mut blobs = Vec::new();
        {
            // One WAL snapshot also covers the saved roofs. CROSS JOIN
            // keeps the tiny frame on the outside of the indexed lookup.
            let db = self.reader.lock().map_err(|_| "Maxless reader poisoned")?;
            // length(BLOB) is available without materializing a large value.
            // A corrupt oversized row therefore yields a type error before
            // either SQLite or Rust needs to allocate its advertised size.
            let mut query = db.prepare_cached(
                "SELECT f.slot, CASE WHEN length(s.payload) <= ?6 THEN s.payload END
                 FROM frame AS f CROSS JOIN slabs AS s
                 WHERE f.slot >= ?1 AND f.slot < ?2 AND s.kind=?3
                 AND s.bottom=f.bottom AND s.x=?4 AND s.z=?5",
            )?;
            let mut rows = query.query(params![
                range.start as i64,
                range.end as i64,
                folder,
                key.0,
                key.1,
                page::maximum()
            ])?;
            let mut budget = Limits::saved().max_bytes;
            while let Some(row) = rows.next()? {
                let slot = usize::try_from(row.get::<_, i64>(0)?)?;
                let data = row.get_ref(1)?.as_blob()?;
                // Normally release the connection before decoding. For
                // unusually large records, consume each slab immediately
                // rather than buffering a whole sky interval of dense NBT.
                if data.len() <= budget {
                    budget -= data.len();
                    blobs.push((slot, data.to_owned()));
                } else {
                    decode(slot, data)?;
                }
            }
        }
        for (slot, data) in blobs {
            decode(slot, &data)?;
        }
        Ok((parts, above))
    }

    fn encode(&self, folder: &str, key: Coord, record: &BackendRecord<'_>) -> Result<Encoded> {
        let root = match record {
            BackendRecord::Delete => return Ok(std::array::from_fn(|_| None)),
            BackendRecord::Tag(tag) => (*tag).clone(),
            BackendRecord::Chunk(chunk, ctx, _) => {
                if folder != "region"
                    || ctx.shape != SHAPE
                    || chunk.layout() != SHAPE.column()
                    || (chunk.x, chunk.z) != key
                {
                    return Err("invalid Maxless column layout".into());
                }
                save::encode_maxless(chunk, ctx)
            }
        };
        let fragments = if folder == "raids" {
            raids::split(&root)?
        } else {
            slabs::split(folder, key, root)?
        };
        let mut out: Encoded = std::array::from_fn(|_| None);
        for (slot, fragment) in fragments.into_iter().enumerate() {
            if let Some(fragment) = fragment {
                let (source, fragment) = if folder == "entities" {
                    slabs::normalized_entities(slot, &fragment).unwrap_or((slot, fragment))
                } else {
                    (slot, fragment)
                };
                out[slot] = Some((source, nbt::write_named(&fragment, Limits::saved())?));
            }
        }
        Ok(out)
    }

    fn positions(&self, low: Coord, high: Coord) -> Result<Vec<Coord>> {
        self.guard(|| {
            let db = self.reader.lock().map_err(|_| "Maxless reader poisoned")?;
            // Use just this window's terrain slots. Sky probes in the same
            // temporary table never make a column part of this simulation.
            let mut query = db.prepare_cached(
                "SELECT DISTINCT s.x, s.z, f.live,
                     CASE WHEN f.live<>255 THEN substr(s.payload,1,1) END
                 FROM frame AS f CROSS JOIN slabs AS s
                 WHERE f.slot < ?1 AND s.kind='region' AND s.bottom=f.bottom
                 AND s.x BETWEEN ?2 AND ?3 AND s.z BETWEEN ?4 AND ?5 ORDER BY s.x,s.z",
            )?;
            let mut rows = query.query(params![
                self.page_count() as i64,
                low.0,
                high.0,
                low.1,
                high.1
            ])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                let live: u8 = row.get(2)?;
                if live != u8::MAX {
                    let mask = row
                        .get_ref(3)?
                        .as_blob()?
                        .first()
                        .ok_or("invalid Maxless coverage")?;
                    if *mask & live == 0 {
                        continue;
                    }
                }
                let key = (row.get(0)?, row.get(1)?);
                if result.last() != Some(&key) {
                    result.push(key);
                }
            }
            Ok(result)
        })
    }
}

impl Backend for Store {
    fn maxless_store(&self) -> Option<&Store> {
        Some(self)
    }

    fn procedural_base(&self) -> bool {
        true
    }

    fn attach_to_pending(&self, chunk: &mut Chunk, ctx: &BackendContext<'_>) -> Result<()> {
        Store::attach_to_pending(self, chunk, ctx)
    }

    fn storage_failure(&self) -> Option<&str> {
        self.failure.get().map(String::as_str)
    }

    fn fail_read(&self, folder: &str, x: i32, z: i32, error: &dyn std::fmt::Display) {
        self.failure
            .get_or_init(|| format!("Maxless {folder} at ({x},{z}): {error}"));
    }

    fn write_status(&self) -> Result<()> {
        self.check()
    }

    fn load_chunk(&self, x: i32, z: i32, ctx: &BackendContext<'_>) -> Result<Option<BackendChunk>> {
        self.guard(|| {
            if ctx.shape != SHAPE {
                return Err("invalid Maxless load layout".into());
            }
            let (parts, above) = self.read("region", (x, z), Projection::Terrain(ctx.registry))?;
            let missing = parts.each_ref().map(Option::is_none);
            let mut chunk = match slabs::join("region", (x, z), parts)? {
                Some(root) => {
                    save::decode_saved_full(&root, ctx).ok_or("invalid Maxless terrain")?
                }
                // A roof alone changes the boundary of an unvisited column.
                None if !above.is_empty() => empty_column(x, z),
                None => return Ok(None),
            };
            (self.restore)(&mut chunk, missing, above)?;
            Ok(Some(BackendChunk::Chunk(Box::new(chunk))))
        })
    }

    fn read_tag(&self, folder: &str, x: i32, z: i32) -> Result<Option<NamedTag>> {
        self.guard(|| {
            let parts = self.read(folder, (x, z), Projection::Records)?.0;
            if folder == "raids" {
                raids::join(parts)
            } else {
                slabs::join(folder, (x, z), parts)
            }
        })
    }

    fn write_batch(
        &self,
        folder: &str,
        records: &[(Coord, BackendRecord<'_>)],
        reject: &mut dyn FnMut(Coord, &std::io::Error),
    ) -> Result<()> {
        let _turn = writer::turn(&self.writer.queue);
        self.guard(|| {
            let mut db = self.writer.lock().map_err(|_| "Maxless writer poisoned")?;
            let tx = writer::begin(&mut db)?;
            {
                // Read any unowned portion after acquiring the transaction.
                // A concurrent adjacent writer cannot overwrite our merge.
                let mut get = tx.prepare_cached(
                    "SELECT CASE WHEN length(payload)<=?5 THEN payload END FROM slabs
                     WHERE kind=?1 AND bottom=?2 AND x=?3 AND z=?4",
                )?;
                let mut put = tx.prepare_cached(
                    "INSERT INTO slabs (kind,bottom,x,z,payload) VALUES (?1,?2,?3,?4,?5)
                     ON CONFLICT(kind,bottom,x,z) DO UPDATE SET payload=excluded.payload
                     WHERE payload<>excluded.payload",
                )?;
                let mut delete = tx.prepare_cached(
                    "DELETE FROM slabs WHERE kind=?1 AND bottom=?2 AND x=?3 AND z=?4",
                )?;
                for &(key, ref record) in records {
                    // Encode all parts of a record before mutating any of
                    // them. Failed encodings remain dirty in SaveDir.
                    let parts = match self.encode(folder, key, record) {
                        Ok(parts) => parts,
                        Err(reason) => {
                            reject(key, &std::io::Error::other(reason.to_string()));
                            continue;
                        }
                    };
                    for (index, bottom) in self.keys[..self.page_count()].iter().enumerate() {
                        if let Some(data) =
                            page::merge(&mut get, folder, key, bottom, self.first(index), &parts)?
                        {
                            put.execute(params![folder, bottom.stored(), key.0, key.1, data])?;
                        } else {
                            delete.execute(params![folder, bottom.stored(), key.0, key.1])?;
                        }
                    }
                }
            }
            self.check()?;
            tx.commit()?;
            Ok(())
        })
    }

    fn region_chunks(&self, rx: i32, rz: i32) -> Result<Vec<Coord>> {
        let x = rx.checked_mul(32).ok_or("invalid region X")?;
        let z = rz.checked_mul(32).ok_or("invalid region Z")?;
        self.positions((x, z), (x + 31, z + 31))
    }

    fn saved_chunk_positions(&self) -> Result<Vec<Coord>> {
        self.positions((i32::MIN, i32::MIN), (i32::MAX, i32::MAX))
    }
}
