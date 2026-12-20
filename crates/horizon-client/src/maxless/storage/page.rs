//! A page contains eight native sections. Aligned solo movement always owns
//! whole pages. An offset writer replaces exactly its bits, reading both
//! partial edges inside the same IMMEDIATE transaction as the write.
use super::{COUNT, Coord, Fragment, HEIGHT, PAGE_FORMAT, Parts};
use crate::Result;
use horizon_core::nbt::{self, Limits};
use lz4_flex::block;
use rusqlite::{OptionalExtension, Statement, params};

pub(super) const WIDTH: usize = 8;
pub(super) const SPAN: usize = WIDTH * HEIGHT as usize;
const _: () = {
    assert!(SPAN == super::super::STRIDE as usize);
    assert!(COUNT.is_multiple_of(WIDTH));
};

// Presence mask, little-endian raw length, address-bound CRC32, then LZ4.
// Every present entry carries its writer's local section index, a length
// and a complete named NBT document. No data or offset is shared by owners.
const HEADER: usize = 9;

pub(super) fn maximum() -> i64 {
    (HEADER + block::get_maximum_output_size(Limits::saved().max_bytes)) as i64
}

pub(super) fn mask(first: i32) -> u8 {
    (0..WIDTH).fold(0, |bits, n| {
        bits | (u8::from((0..COUNT as i32).contains(&(first + n as i32))) << n)
    })
}

fn checksum(
    folder: &str,
    (x, z): Coord,
    bottom: &super::address::Key,
    mask: u8,
    bytes: &[u8],
) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&PAGE_FORMAT.to_le_bytes());
    crc.update(folder.as_bytes());
    crc.update(&x.to_le_bytes());
    crc.update(&z.to_le_bytes());
    bottom.update_crc(&mut crc);
    crc.update(&[mask]);
    crc.update(bytes);
    crc.finalize()
}

pub(super) fn decode_record(source: usize, bytes: &[u8]) -> Result<Fragment> {
    let (root, read) = nbt::read_named(bytes, Limits::saved())?;
    if read != bytes.len() {
        return Err("trailing data in Maxless section".into());
    }
    Ok(Fragment { source, root })
}

pub(super) fn visit(
    folder: &str,
    key: Coord,
    bottom: &super::address::Key,
    data: &[u8],
    mut entry: impl FnMut(usize, usize, &[u8]) -> Result<()>,
) -> Result<()> {
    let Some((header, compressed)) = data.split_at_checked(HEADER) else {
        return Err("truncated Maxless slab header".into());
    };
    let mask = header[0];
    let len = u32::from_le_bytes(header[1..5].try_into()?) as usize;
    let crc = u32::from_le_bytes(header[5..9].try_into()?);
    if mask == 0 || len == 0 || len > Limits::saved().max_bytes {
        return Err("invalid Maxless slab header".into());
    }
    let mut bytes = vec![0; len];
    if block::decompress_into(compressed, &mut bytes)? != len
        || checksum(folder, key, bottom, mask, &bytes) != crc
    {
        return Err("corrupt Maxless slab".into());
    }
    let mut rest = bytes.as_slice();
    for n in 0..WIDTH {
        if mask & (1 << n) == 0 {
            continue;
        }
        let (head, body) = rest.split_at_checked(5).ok_or("short Maxless entry")?;
        let source = usize::from(head[0]);
        let size = u32::from_le_bytes(head[1..5].try_into()?) as usize;
        if source >= COUNT || size == 0 {
            return Err("invalid Maxless section header".into());
        }
        let (chunk, next) = body.split_at_checked(size).ok_or("short Maxless section")?;
        entry(n, source, chunk)?;
        rest = next;
    }
    if !rest.is_empty() {
        return Err("trailing data in Maxless slab".into());
    }
    Ok(())
}

fn append(out: &mut Vec<u8>, source: usize, raw: &[u8]) -> Result<()> {
    if raw.len() + 5 > Limits::saved().max_bytes.saturating_sub(out.len()) {
        return Err("Maxless page exceeds the saved block limit".into());
    }
    out.push(source as u8);
    out.extend_from_slice(&u32::try_from(raw.len())?.to_le_bytes());
    out.extend_from_slice(raw);
    Ok(())
}

pub(super) fn merge(
    get: &mut Statement<'_>,
    folder: &str,
    key: Coord,
    bottom: &super::address::Key,
    first: i32,
    parts: &Parts<Vec<u8>>,
) -> Result<Option<Vec<u8>>> {
    // Preserve records owned by neighbors byte-for-byte. Even clearing this
    // writer's entire interval must leave their data alone.
    let live = mask(first);
    let mut kept: [Option<(usize, Vec<u8>)>; WIDTH] = Default::default();
    if live != u8::MAX {
        let old: Option<Vec<u8>> = get
            .query_row(
                params![folder, bottom.stored(), key.0, key.1, maximum()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(data) = old {
            visit(folder, key, bottom, &data, |n, source, raw| {
                if live & (1 << n) == 0 {
                    kept[n] = Some((source, raw.to_vec()));
                }
                Ok(())
            })?;
        }
    }
    let mut mask = 0u8;
    let mut bytes = Vec::new();
    for (n, other) in kept.iter().enumerate() {
        let local = first + n as i32;
        let (source, raw) = if (0..COUNT as i32).contains(&local) {
            let Some(raw) = &parts[local as usize] else {
                continue;
            };
            (local as usize, raw)
        } else {
            let Some((source, raw)) = other else { continue };
            (*source, raw)
        };
        append(&mut bytes, source, raw)?;
        mask |= 1 << n;
    }
    if mask == 0 {
        return Ok(None);
    }
    let mut out = vec![0; HEADER + block::get_maximum_output_size(bytes.len())];
    out[0] = mask;
    out[1..5].copy_from_slice(&u32::try_from(bytes.len())?.to_le_bytes());
    out[5..9].copy_from_slice(&checksum(folder, key, bottom, mask, &bytes).to_le_bytes());
    let len = block::compress_into(&bytes, &mut out[HEADER..])?;
    out.truncate(HEADER + len);
    Ok(Some(out))
}
