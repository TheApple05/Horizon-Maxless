//! Disk records for an active Maxless window.
//!
//! A window owns exactly three adjacent 128-block slabs. Only their absolute
//! bottoms reach SQLite, as signed big-endian integers. Moving a window one
//! step therefore reuses two slabs without a scan, a copy, or any renaming.
//! SaveDir is still responsible for pending writes and the lifetime of its
//! snapshots. Flush the old window before admitting another writer to its slabs.
use super::terrain::Terrain;
use crate::{
    Result,
    chunk::Chunk,
    save::{self, Backend, BackendChunk, BackendContext, BackendRecord, LevelShape},
};
use horizon_core::nbt::{self, Limits, NamedTag};
use lz4_flex::block;
use num_bigint::BigInt;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

#[cfg(test)]
mod native_tests;
mod slabs;
#[cfg(test)]
mod tests;

const FORMAT: i32 = 1;
const APPLICATION: i32 = i32::from_be_bytes(*b"HMX1");
const DIRECTORY: &str = "maxless";
const FILE: &str = "terrain.sqlite3";
const HEIGHT: i32 = 128;
const BOTTOM: i32 = LevelShape::OVERWORLD.min_y;
const COUNT: usize = (LevelShape::OVERWORLD.height / HEIGHT) as usize;
const SECTIONS: usize = (HEIGHT / 16) as usize;
type Parts<T> = [Option<T>; COUNT];
type Coord = (i32, i32);
type Restore = dyn Fn(&mut Chunk, [bool; COUNT]) -> Result<()> + Send + Sync;

/// The source slot is recorded with each NBT fragment. Coordinates remain
/// untouched during a save, including the fractional position of entities.
struct Fragment {
    source: usize,
    root: NamedTag,
}

pub struct Store {
    keys: [Vec<u8>; COUNT],
    reader: Mutex<Connection>,
    writer: Mutex<Connection>,
    failure: OnceLock<String>,
    restore: Box<Restore>,
}

fn fill_missing(
    chunk: &mut Chunk,
    missing: [bool; COUNT],
    generate: impl FnOnce(i32, i32) -> Chunk,
) -> Result<()> {
    if !missing.contains(&true) {
        return Ok(());
    }
    let generated = generate(chunk.x, chunk.z);
    if generated.sections.len() != COUNT * SECTIONS {
        return Err("unexpected Maxless terrain height".into());
    }
    // A freshly decoded chunk has no cached height data. Copy only
    // the missing sections, including their biomes. A saved air
    // section is an edit in its own right.
    for (index, section) in generated.sections.into_iter().enumerate() {
        if missing[index / SECTIONS] {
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

impl Store {
    /// Called once, before publishing the metadata of a new world. A second
    /// create, including on an unknown or damaged file, must never overwrite it.
    pub fn create(world_root: &Path) -> Result<()> {
        let dir = world_root.join(DIRECTORY);
        fs::create_dir_all(&dir)?;
        let path = dir.join(FILE);
        fs::File::create_new(&path)?;
        let mut db = connect(&path)?;
        let mode: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if mode != "wal" {
            return Err("Maxless requires SQLite WAL support".into());
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE slabs (
                kind TEXT NOT NULL CHECK(kind IN ('region','entities','poi')),
                bottom BLOB NOT NULL,
                x INTEGER NOT NULL,
                z INTEGER NOT NULL,
                payload BLOB NOT NULL,
                PRIMARY KEY(kind, bottom, x, z)
             ) WITHOUT ROWID, STRICT;",
        )?;
        tx.pragma_update(None, "application_id", APPLICATION)?;
        tx.pragma_update(None, "user_version", FORMAT)?;
        tx.commit()?;
        Ok(())
    }

    pub fn open(world_root: &Path, origin: BigInt, terrain: Arc<Terrain>) -> Result<Self> {
        Self::with_loader(world_root, origin, move |chunk, missing| {
            fill_missing(chunk, missing, |x, z| terrain.column(x, z))?;
            // Rebuild transient sky metadata here, even in a fully saved window.
            Ok(())
        })
    }

    #[cfg(test)]
    fn with_generator(
        world_root: &Path,
        origin: BigInt,
        generate: impl Fn(i32, i32) -> Chunk + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::with_loader(world_root, origin, move |chunk, missing| {
            fill_missing(chunk, missing, &generate)
        })
    }

    fn with_loader(
        world_root: &Path,
        origin: BigInt,
        restore: impl Fn(&mut Chunk, [bool; COUNT]) -> Result<()> + Send + Sync + 'static,
    ) -> Result<Self> {
        if &origin % HEIGHT != BigInt::ZERO {
            return Err("misaligned Maxless window origin".into());
        }
        let path = world_root.join(DIRECTORY).join(FILE);
        let writer = connect(&path)?;
        let application: i32 = writer.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let version: i32 = writer.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let mode: String = writer.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if (application, version) != (APPLICATION, FORMAT) || mode != "wal" {
            return Err(
                format!("unsupported or damaged Maxless store at {}", path.display()).into(),
            );
        }
        writer.prepare("SELECT kind, bottom, x, z, payload FROM slabs LIMIT 0")?;
        let reader = connect(&path)?;
        reader.execute_batch("PRAGMA query_only = ON")?;
        Ok(Self {
            keys: std::array::from_fn(|i| {
                (&origin + (BOTTOM + i as i32 * HEIGHT)).to_signed_bytes_be()
            }),
            reader: Mutex::new(reader),
            writer: Mutex::new(writer),
            failure: OnceLock::new(),
            restore: Box::new(restore),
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

    fn read(&self, folder: &str, key: Coord) -> Result<Parts<Fragment>> {
        let mut blobs: Parts<Vec<u8>> = Default::default();
        {
            // Fetch the three records in one WAL snapshot. Do not hold the
            // connection while unpacking them or generating absent terrain.
            let db = self.reader.lock().map_err(|_| "Maxless reader poisoned")?;
            // length(BLOB) is available without materializing a large value.
            // A corrupt oversized row therefore yields a type error before
            // either SQLite or Rust needs to allocate its advertised size.
            let mut query = db.prepare_cached(
                "SELECT bottom, CASE WHEN length(payload) <= ?7 THEN payload END FROM slabs
                 WHERE kind=?1 AND bottom IN (?2,?3,?4) AND x=?5 AND z=?6",
            )?;
            let [a, b, c] = &self.keys;
            let maximum = HEADER + block::get_maximum_output_size(Limits::saved().max_bytes);
            let mut rows = query.query(params![folder, a, b, c, key.0, key.1, maximum as i64])?;
            while let Some(row) = rows.next()? {
                let bottom = row.get_ref(0)?.as_blob()?;
                let slot = self
                    .keys
                    .iter()
                    .position(|v| v == bottom)
                    .ok_or("unexpected slab")?;
                let data = row.get_ref(1)?.as_blob()?;
                blobs[slot] = Some(data.to_owned());
            }
        }
        let mut parts: Parts<Fragment> = Default::default();
        for (slot, blob) in blobs.into_iter().enumerate() {
            if let Some(data) = blob {
                parts[slot] = Some(unpack(folder, key, &self.keys[slot], &data)?);
            }
        }
        Ok(parts)
    }

    fn encode(
        &self,
        folder: &str,
        key: Coord,
        record: &BackendRecord<'_>,
    ) -> Result<Parts<Vec<u8>>> {
        let root = match record {
            BackendRecord::Delete => return Ok(Default::default()),
            BackendRecord::Tag(tag) => (*tag).clone(),
            BackendRecord::Chunk(chunk, ctx, _) => {
                if folder != "region" || ctx.shape != LevelShape::OVERWORLD {
                    return Err("invalid Maxless column layout".into());
                }
                save::encode_with(chunk, ctx.registry, ctx.biomes, ctx.tables, ctx.shape)
            }
        };
        let fragments = slabs::split(folder, key, root)?;
        let mut out: Parts<Vec<u8>> = Default::default();
        for (slot, fragment) in fragments.into_iter().enumerate() {
            if let Some(fragment) = fragment {
                out[slot] = Some(pack(folder, key, &self.keys[slot], slot, &fragment)?);
            }
        }
        Ok(out)
    }

    fn positions(&self, low: Coord, high: Coord) -> Result<Vec<Coord>> {
        self.guard(|| {
            let db = self.reader.lock().map_err(|_| "Maxless reader poisoned")?;
            let mut query = db.prepare_cached(
                "SELECT DISTINCT x, z FROM slabs
                 WHERE kind='region' AND bottom IN (?1,?2,?3)
                 AND x BETWEEN ?4 AND ?5 AND z BETWEEN ?6 AND ?7 ORDER BY x,z",
            )?;
            let [a, b, c] = &self.keys;
            let rows = query.query_map(params![a, b, c, low.0, high.0, low.1, high.1], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

impl Backend for Store {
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
            if ctx.shape != LevelShape::OVERWORLD {
                return Err("invalid Maxless load layout".into());
            }
            let parts = self.read("region", (x, z))?;
            let missing = parts.each_ref().map(Option::is_none);
            let Some(root) = slabs::join("region", (x, z), parts)? else {
                return Ok(None);
            };
            let mut chunk = save::decode_saved_full(&root, ctx).ok_or("invalid Maxless terrain")?;
            (self.restore)(&mut chunk, missing)?;
            Ok(Some(BackendChunk::Chunk(Box::new(chunk))))
        })
    }

    fn read_tag(&self, folder: &str, x: i32, z: i32) -> Result<Option<NamedTag>> {
        self.guard(|| slabs::join(folder, (x, z), self.read(folder, (x, z))?))
    }

    fn write_batch(
        &self,
        folder: &str,
        records: &[(Coord, BackendRecord<'_>)],
        reject: &mut dyn FnMut(Coord, &std::io::Error),
    ) -> Result<()> {
        self.guard(|| {
            let mut db = self.writer.lock().map_err(|_| "Maxless writer poisoned")?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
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
                    for (bottom, data) in self.keys.iter().zip(parts) {
                        if let Some(data) = data {
                            put.execute(params![folder, bottom, key.0, key.1, data])?;
                        } else {
                            delete.execute(params![folder, bottom, key.0, key.1])?;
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

// One byte for the source slot, then little-endian length and CRC32 of
// the uncompressed NBT and its address. A misplaced record is also corrupt.
const HEADER: usize = 9;

fn checksum(folder: &str, (x, z): Coord, bottom: &[u8], slot: u8, bytes: &[u8]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(folder.as_bytes());
    crc.update(&x.to_le_bytes());
    crc.update(&z.to_le_bytes());
    crc.update(bottom);
    crc.update(&[slot]);
    crc.update(bytes);
    crc.finalize()
}

fn pack(folder: &str, key: Coord, bottom: &[u8], slot: usize, root: &NamedTag) -> Result<Vec<u8>> {
    let bytes = nbt::write_named(root, Limits::saved())?;
    let mut out = vec![0; HEADER + block::get_maximum_output_size(bytes.len())];
    out[0] = slot as u8;
    out[1..5].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    out[5..9].copy_from_slice(&checksum(folder, key, bottom, slot as u8, &bytes).to_le_bytes());
    let len = block::compress_into(&bytes, &mut out[HEADER..])?;
    out.truncate(HEADER + len);
    Ok(out)
}

fn unpack(folder: &str, key: Coord, bottom: &[u8], data: &[u8]) -> Result<Fragment> {
    let Some((header, compressed)) = data.split_at_checked(HEADER) else {
        return Err("truncated Maxless slab header".into());
    };
    let source = usize::from(header[0]);
    let len = u32::from_le_bytes(header[1..5].try_into()?) as usize;
    let crc = u32::from_le_bytes(header[5..9].try_into()?);
    if source >= COUNT || len == 0 || len > Limits::saved().max_bytes {
        return Err("invalid Maxless slab header".into());
    }
    let mut bytes = vec![0; len];
    if block::decompress_into(compressed, &mut bytes)? != len
        || checksum(folder, key, bottom, source as u8, &bytes) != crc
    {
        return Err("corrupt Maxless slab".into());
    }
    let (root, read) = nbt::read_named(&bytes, Limits::saved())?;
    if read != len {
        return Err("trailing data in Maxless slab".into());
    }
    Ok(Fragment { source, root })
}
