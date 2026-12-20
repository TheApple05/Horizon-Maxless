//! Keep common page addresses inline. A wider signed height shares its
//! prefix across every column and storage kind in a 65,536-block interval.
//! Only the database index uses the short key. The checksum is always
//! computed against the real absolute address.
use super::{FORMAT, SPARSE_FORMAT, sparse};
use crate::{
    Result,
    maxless::{ADDRESS_BYTES, BigInt, compact::Prefix, signed_value},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::sync::Arc;

const INLINE: usize = 32;
const SUFFIX: usize = 2;
const PACKED: usize = 2 + size_of::<i64>() + SUFFIX;

/// CRC(A || B) = shift(len(B), CRC(A)) XOR CRC(B). The shift for a
/// fixed byte count is linear over XOR. Ask crc32fast for the contribution
/// of each input bit once, then tabulate the four bytes independently.
/// One 4 KiB table serves every column and physical page on this prefix.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Shift {
    len: u64,
    table: [[u32; 256]; 4],
}

impl Shift {
    fn new(len: u64) -> Self {
        let suffix = crc32fast::Hasher::new_with_initial_len(0, len);
        let mut table = [[0; 256]; 4];
        for (byte, row) in table.iter_mut().enumerate() {
            for bit in 0..8 {
                let mut single = crc32fast::Hasher::new_with_initial(1 << (8 * byte + bit));
                single.combine(&suffix);
                let contribution = single.finalize();
                let half = 1 << bit;
                for i in 0..half {
                    row[half + i] = row[i] ^ contribution;
                }
            }
        }
        Self { len, table }
    }

    fn append(&self, state: &mut crc32fast::Hasher, address_crc: u32) {
        let [a, b, c, d] = state.clone().finalize().to_le_bytes();
        let shifted = self.table[0][a as usize]
            ^ self.table[1][b as usize]
            ^ self.table[2][c as usize]
            ^ self.table[3][d as usize];
        *state = crc32fast::Hasher::new_with_initial_len(
            shifted ^ address_crc,
            state.total_len() + self.len,
        );
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Key {
    Inline(Vec<u8>),
    Packed {
        bytes: [u8; PACKED],
        absolute_crc: u32,
        shift: Arc<Shift>,
    },
}

impl Key {
    pub(super) fn stored(&self) -> &[u8] {
        match self {
            Self::Inline(b) => b,
            Self::Packed { bytes, .. } => bytes,
        }
    }

    /// Equivalent to updating with the canonical signed address, including
    /// its full high bytes. The database's prefix id never enters a page CRC.
    pub(super) fn update_crc(&self, crc: &mut crc32fast::Hasher) {
        match self {
            Self::Inline(b) => crc.update(b),
            Self::Packed {
                absolute_crc,
                shift,
                ..
            } => shift.append(crc, *absolute_crc),
        }
    }
}

fn checksum(id: i64, prefix: &[u8]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&id.to_be_bytes());
    crc.update(prefix);
    crc.finalize()
}

// Let H = 2^(8*INLINE_BYTES - 1). A v6 origin was inside [-H,H), but
// its first physical page could start at -H-64, and overhead probes could
// reach H. Both extensions are shorter than a 65,536-block interval. Only
// these two signed prefixes can therefore need a new return hash.
const LEGACY_BITS: u64 = (crate::maxless::compact::INLINE_BYTES * 8 - 1) as u64;

fn legacy_edges() -> &'static [Vec<u8>; 2] {
    use std::sync::LazyLock;
    static KEYS: LazyLock<[Vec<u8>; 2]> = LazyLock::new(|| {
        let h = BigInt::from(1u8) << (LEGACY_BITS as usize - SUFFIX * 8);
        [h.to_signed_bytes_be(), (-h - 1i32).to_signed_bytes_be()]
    });
    &KEYS
}

/// A one-time, bounded-per-row check before advancing a v6 schema. A
/// damaged prefix must not make an old backup unreadable to its old build.
/// No slab payloads are read or rewritten here.
pub(super) fn verify_legacy(db: &Connection) -> Result<()> {
    let largest = crate::maxless::compact::INLINE_BYTES + 1 - SUFFIX;
    let mut query = db.prepare(
        "SELECT id,CASE WHEN length(prefix) BETWEEN ?1 AND ?2 THEN prefix END,crc FROM prefixes",
    )?;
    let mut rows = query.query(params![(INLINE + 1 - SUFFIX) as i64, largest as i64])?;
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        let key = row.get_ref(1)?.as_blob()?;
        let crc = row.get::<_, u32>(2)?;
        if id <= 0 || crc != checksum(id, key) {
            return Err("Invalid Maxless altitude prefix during upgrade".into());
        }
        signed_value(key)?;
        if key.len() == largest && !legacy_edges().iter().any(|edge| edge == key) {
            return Err("Maxless v6 prefix outside the supported address range".into());
        }
    }
    Ok(())
}

/// Some early v7 upgrades added the lookup column but missed v6 page
/// padding. Two indexed probes cover these rows even on a return from a
/// different altitude. A read-only view must never perform a repair.
pub(super) fn missing_legacy_digest(db: &Connection) -> Result<bool> {
    let mut query =
        db.prepare("SELECT EXISTS(SELECT 1 FROM prefixes WHERE prefix=?1 AND digest IS NULL)")?;
    for key in legacy_edges() {
        if query.query_row([key], |r| r.get::<_, bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Run inside the writer's upgrade transaction. Reconstruct only absent
/// derived metadata, never overwrite a mismatched digest or repair a CRC.
pub(super) fn backfill_legacy(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    for key in legacy_edges() {
        let row = tx
            .query_row(
                "SELECT id,crc FROM prefixes WHERE prefix=?1 AND digest IS NULL",
                [key],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)),
            )
            .optional()?;
        let Some((id, crc)) = row else {
            // Also verify any companion row from a partial, older upgrade.
            find(tx, key)?;
            continue;
        };
        if id <= 0 || crc != checksum(id, key) {
            return Err("Invalid Maxless altitude prefix during upgrade".into());
        }
        let digest = Prefix::digest(key).ok_or("Expected a wide Maxless padding address")?;
        let changed = tx.execute(
            "UPDATE prefixes SET digest=?1 WHERE id=?2 AND digest IS NULL",
            params![digest, id],
        )?;
        if changed != 1 || find(tx, key)? != Some(id) {
            return Err("Missing Maxless padding address during upgrade".into());
        }
    }
    Ok(())
}

fn schema(db: &Connection) -> Result<i32> {
    Ok(db.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

fn check_sparse_schema(db: &Connection) -> Result<()> {
    if schema(db)? != SPARSE_FORMAT {
        return Err("Invalid Maxless prefix for the current storage version".into());
    }
    Ok(())
}

/// Old raw keys remain valid, even after the first short insertion. Try the
/// compact primary lookup before falling back to the exact original bytes.
/// Hashes and checksums are always over the logical, unabridged prefix.
struct Address<'a> {
    full: &'a [u8],
    short: Option<sparse::Code>,
    digest: Option<[u8; 32]>,
}

impl<'a> Address<'a> {
    fn new(full: &'a [u8]) -> Self {
        Self {
            full,
            short: sparse::encode(full),
            digest: Prefix::digest(full),
        }
    }

    fn lookup(&self, db: &Connection) -> Result<Option<i64>> {
        let mut query =
            db.prepare_cached("SELECT id, crc, digest FROM prefixes WHERE prefix=?1")?;
        for key in self.short.as_deref().into_iter().chain([self.full]) {
            let row = query
                .query_row([key], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, Option<[u8; 32]>>(2)?,
                    ))
                })
                .optional()?;
            let Some((id, crc, digest)) = row else {
                continue;
            };
            if key.len() <= INLINE - SUFFIX {
                check_sparse_schema(db)?;
            }
            if id <= 0 || crc != checksum(id, self.full) || digest != self.digest {
                return Err("Invalid Maxless altitude prefix".into());
            }
            return Ok(Some(id));
        }
        Ok(None)
    }

    fn find(&self, db: &Connection) -> Result<Option<i64>> {
        let found = self.lookup(db)?;
        // An altered physical key must not look like unexplored terrain
        // while its original digest is still present. A concurrent writer
        // may have committed between the two probes. Recheck the binding
        // before rejecting it. Registered IDs are append-only.
        if found.is_none()
            && let Some(digest) = self.digest
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM prefixes WHERE digest=?1)",
                [digest],
                |r| r.get::<_, bool>(0),
            )?
        {
            return self
                .lookup(db)?
                .map(Some)
                .ok_or_else(|| "Invalid Maxless altitude prefix".into());
        }
        Ok(found)
    }
}

fn find(db: &Connection, prefix: &[u8]) -> Result<Option<i64>> {
    Address::new(prefix).find(db)
}

/// Resolve a return only against a prefix registered by this world.
/// The unique index prevents admitting two distinct matching prefixes.
/// Check the binding and canonical signed encoding again on every read.
pub(super) fn resolve(db: &Connection, prefix: &Prefix) -> Result<BigInt> {
    let (id, stored, crc): (i64, Vec<u8>, u32) = db.query_row(
        "SELECT id,prefix,crc FROM prefixes WHERE digest=?1 AND length(prefix)<=?2",
        params![prefix.digest, (ADDRESS_BYTES - SUFFIX) as i64],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut high = if stored.len() <= INLINE - SUFFIX {
        check_sparse_schema(db)?;
        sparse::expand(&stored, ADDRESS_BYTES - SUFFIX)?
    } else {
        stored
    };
    if id <= 0 || crc != checksum(id, &high) || Prefix::digest(&high) != Some(prefix.digest) {
        return Err("Invalid Maxless return address".into());
    }
    high.extend(prefix.low.to_be_bytes());
    signed_value(&high)
}

fn pack(id: i64, suffix: &[u8]) -> [u8; PACKED] {
    // No minimal signed big-endian integer can start with two zero bytes.
    // This makes the two key spaces disjoint.
    let mut key = [0u8; PACKED];
    key[2..PACKED - SUFFIX].copy_from_slice(&id.to_be_bytes());
    key[PACKED - SUFFIX..].copy_from_slice(suffix);
    key
}

/// Multiple live windows at a distant height can share the same prefix.
/// Query again inside the write transaction after a concurrent insertion.
fn intern(db: &mut Connection, prefix: &[u8]) -> Result<i64> {
    let address = Address::new(prefix);
    if let Some(id) = address.find(db)? {
        return Ok(id);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = if let Some(id) = address.find(&tx)? {
        id
    } else {
        let last: i64 =
            tx.query_row("SELECT coalesce(max(id),0) FROM prefixes", [], |r| r.get(0))?;
        let id = last
            .checked_add(1)
            .filter(|&i| i > 0)
            .ok_or("Invalid Maxless altitude prefix index")?;
        if address.short.is_some() {
            match schema(&tx)? {
                FORMAT => tx.pragma_update(None, "user_version", SPARSE_FORMAT)?,
                SPARSE_FORMAT => {}
                _ => return Err("Maxless store changed during prefix registration".into()),
            }
        }
        let stored = address.short.as_deref().unwrap_or(prefix);
        tx.execute(
            "INSERT INTO prefixes(id,prefix,crc,digest) VALUES (?1,?2,?3,?4)",
            params![id, stored, checksum(id, prefix), address.digest],
        )?;
        id
    };
    tx.commit()?;
    Ok(id)
}

/// A view outside the current simulation must never intern new prefixes.
pub(super) fn reader<'a>(
    db: &'a Connection,
    origin: &'a BigInt,
) -> impl FnMut(i32) -> Result<Option<Key>> + 'a {
    sequence(origin, |prefix| find(db, prefix))
}

pub(super) fn writer<'a>(
    db: &'a mut Connection,
    origin: &'a BigInt,
) -> impl FnMut(i32) -> Result<Key> + 'a {
    let mut bind = sequence(origin, |prefix| intern(db, prefix).map(Some));
    move |offset| bind(offset)?.ok_or_else(|| "missing Maxless prefix after insertion".into())
}

struct Binding {
    carry: i64,
    found: Option<(i64, crc32fast::Hasher, Arc<Shift>)>,
}

/// Within one 65,536-block interval, all addresses above the inline
/// threshold share the same canonical high bytes. Account for negative
/// positions and carries with Euclidean division. Cache a missing lookup
/// too. The cache belongs to this connection and this frame only.
fn sequence<'a>(
    origin: &'a BigInt,
    mut resolve: impl FnMut(&[u8]) -> Result<Option<i64>> + 'a,
) -> impl FnMut(i32) -> Result<Option<Key>> + 'a {
    let residue = i64::from(crate::maxless::compact::low16(origin));
    let mut previous: Option<Binding> = None;
    move |offset| {
        let inline = || Some(Key::Inline((origin + offset).to_signed_bytes_be()));
        // Even an i32 offset cannot carry a value of at most 254 bits
        // outside the inline range.
        if origin.bits() <= (8 * INLINE - 2) as u64 {
            return Ok(inline());
        }
        let sum = residue + i64::from(offset);
        let carry = sum.div_euclid(1 << 16);
        if previous.as_ref().is_none_or(|b| b.carry != carry) {
            let high = ((origin >> 16usize) + carry).to_signed_bytes_be();
            if high.len() <= INLINE - SUFFIX {
                return Ok(inline());
            }
            let found = resolve(&high)?.map(|id| {
                let mut crc = crc32fast::Hasher::new();
                crc.update(&high);
                let shift = Arc::new(Shift::new(crc.total_len() + SUFFIX as u64));
                (id, crc, shift)
            });
            previous = Some(Binding { carry, found });
        }
        let Some((id, prefix, shift)) = previous.as_ref().and_then(|b| b.found.as_ref()) else {
            return Ok(None);
        };
        let low = (sum as u16).to_be_bytes();
        let mut crc = prefix.clone();
        crc.update(&low);
        Ok(Some(Key::Packed {
            bytes: pack(*id, &low),
            shift: Arc::clone(shift),
            absolute_crc: crc.finalize(),
        }))
    }
}
