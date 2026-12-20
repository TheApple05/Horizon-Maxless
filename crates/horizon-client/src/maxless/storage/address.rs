//! Keep common page addresses inline. A wider signed height shares its
//! prefix across every column and storage kind in a 65,536-block interval.
//! Only the database index uses the short key. The checksum is always
//! computed against the real absolute address.
use crate::{
    Result,
    maxless::{ADDRESS_BYTES, BigInt, compact::Prefix, signed_value},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

const INLINE: usize = 32;
const SUFFIX: usize = 2;
const PACKED: usize = 2 + size_of::<i64>() + SUFFIX;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub(super) absolute: Vec<u8>,
    short: Option<[u8; PACKED]>,
}

impl Key {
    pub(super) fn stored(&self) -> &[u8] {
        self.short
            .as_ref()
            .map_or(self.absolute.as_slice(), |key| key.as_slice())
    }
}

fn checksum(id: i64, prefix: &[u8]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&id.to_be_bytes());
    crc.update(prefix);
    crc.finalize()
}

fn find(db: &Connection, prefix: &[u8]) -> Result<Option<i64>> {
    let row = db
        .prepare_cached("SELECT id, crc, digest FROM prefixes WHERE prefix=?1")?
        .query_row([prefix], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, Option<[u8; 32]>>(2)?,
            ))
        })
        .optional()?;
    let Some((id, crc, digest)) = row else {
        return Ok(None);
    };
    if id <= 0 || crc != checksum(id, prefix) || digest != Prefix::digest(prefix) {
        return Err("Invalid Maxless altitude prefix".into());
    }
    Ok(Some(id))
}

/// Resolve a return only against a prefix registered by this world.
/// The unique index prevents admitting two distinct matching prefixes.
/// Check the binding and canonical signed encoding again on every read.
pub(super) fn resolve(db: &Connection, prefix: &Prefix) -> Result<BigInt> {
    let (id, mut high, crc): (i64, Vec<u8>, u32) = db.query_row(
        "SELECT id,prefix,crc FROM prefixes WHERE digest=?1 AND length(prefix)<=?2",
        params![prefix.digest, (ADDRESS_BYTES - SUFFIX) as i64],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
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

/// A view outside the current simulation must never intern new prefixes.
pub(super) fn lookup(db: &Connection, absolute: Vec<u8>) -> Result<Option<Key>> {
    let short = if absolute.len() <= INLINE {
        None
    } else {
        let (high, low) = absolute.split_at(absolute.len() - SUFFIX);
        let Some(id) = find(db, high)? else {
            return Ok(None);
        };
        Some(pack(id, low))
    };
    Ok(Some(Key { absolute, short }))
}

/// Multiple live windows at a distant height can share the same prefix.
/// Query again inside the write transaction after a concurrent insertion.
fn intern(db: &mut Connection, prefix: &[u8]) -> Result<i64> {
    if let Some(id) = find(db, prefix)? {
        return Ok(id);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = if let Some(id) = find(&tx, prefix)? {
        id
    } else {
        let last: i64 =
            tx.query_row("SELECT coalesce(max(id),0) FROM prefixes", [], |r| r.get(0))?;
        let id = last
            .checked_add(1)
            .filter(|&i| i > 0)
            .ok_or("Invalid Maxless altitude prefix index")?;
        tx.execute(
            "INSERT INTO prefixes(id,prefix,crc,digest) VALUES (?1,?2,?3,?4)",
            params![id, prefix, checksum(id, prefix), Prefix::digest(prefix)],
        )?;
        id
    };
    tx.commit()?;
    Ok(id)
}

/// The keys are consecutive. Even the largest daylight probe interval is
/// shorter than 2^16, so there are at most two distinct long prefixes.
pub(super) fn index(
    db: &mut Connection,
    heights: impl Iterator<Item = Vec<u8>>,
) -> Result<Vec<Key>> {
    let mut keys: Vec<Key> = Vec::new();
    for absolute in heights {
        let short = if absolute.len() <= INLINE {
            None
        } else {
            let (high, low) = absolute.split_at(absolute.len() - SUFFIX);
            if let Some(previous) = keys.last()
                && let Some(mut key) = previous.short
                && previous.absolute[..previous.absolute.len() - SUFFIX] == *high
            {
                key[PACKED - SUFFIX..].copy_from_slice(low);
                Some(key)
            } else {
                Some(pack(intern(db, high)?, low))
            }
        };
        keys.push(Key { absolute, short });
    }
    Ok(keys)
}
