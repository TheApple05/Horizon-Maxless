//! Large sleeping-pearl addresses use the durable prefix of the block
//! containing the pearl. Its fraction still lives in Pos. A new window
//! therefore changes only the local position, never the saved reference.
use super::{DIMENSION, Dim, ORIGIN, Tag, maxless};
use maxless::{
    Window,
    compact::{INLINE_BYTES, Prefix},
};

const BLOCK: &str = "BlockV1";
const PAYLOAD: usize = 16 + 32 + 2; // World ID, prefix digest, low bits.
const FIRST: i32 = maxless::SHAPE.min_y;
const LAST: i32 = FIRST + maxless::SHAPE.height - 1;
const _: () = assert!(LAST - FIRST < u16::MAX as i32);

/// Using a compound under the existing origin key keeps older readers from
/// mistaking a reference for either a signed integer or an unmarked pearl.
#[derive(Clone, Copy)]
struct Address {
    world: [u8; 16],
    block: Prefix,
}

impl Address {
    fn tag(self) -> Tag {
        let mut bytes = Vec::with_capacity(PAYLOAD + size_of::<u32>());
        bytes.extend(self.world);
        bytes.extend(self.block.digest);
        bytes.extend(self.block.low.to_be_bytes());
        // The database verifies the prefix. Also protect the low bits and
        // world binding from damage to this particular saved record.
        let check = crc32fast::hash(&bytes);
        bytes.extend(check.to_be_bytes());
        Tag::compound([(BLOCK, Tag::ByteArray(bytes))])
    }

    fn read(origin: &Tag) -> Option<Self> {
        if !matches!(origin, Tag::Compound(fields) if fields.len() == 1) {
            return None;
        }
        let Tag::ByteArray(bytes) = origin.get(BLOCK)? else {
            return None;
        };
        let (payload, check) = bytes.split_last_chunk::<4>()?;
        if payload.len() != PAYLOAD || crc32fast::hash(payload) != u32::from_be_bytes(*check) {
            return None;
        }
        let (world, rest) = payload.split_first_chunk::<16>()?;
        let (digest, low) = rest.split_first_chunk::<32>()?;
        Some(Self {
            world: *world,
            block: Prefix {
                digest: *digest,
                low: u16::from_be_bytes(low.try_into().ok()?),
            },
        })
    }
}

/// The store registers the prefixes covering both edges of an active window.
/// Its 640 blocks touch at most two 65,536-block prefix intervals.
struct Interval {
    dim: Dim,
    at: i32,
    anchor: Address,
    verified: Option<bool>,
}

/// Lives only for one join, rebase or save. Its size depends on the active
/// windows, never on the number of pearls or distinct values in a file.
#[derive(Default)]
pub(super) struct Bindings(Vec<Interval>);

impl Bindings {
    pub(super) fn new<'a>(frames: impl IntoIterator<Item = (Dim, &'a Window)>) -> Self {
        let mut intervals = Vec::new();
        for (dim, frame) in frames {
            // Even a carry anywhere in this window still fits inline.
            if frame.origin.bits() < INLINE_BYTES as u64 * 8 - 2 {
                continue;
            }
            for at in [FIRST, LAST] {
                let Some(block) = Prefix::for_block(&(&frame.origin + at)) else {
                    continue;
                };
                intervals.push(Interval {
                    dim,
                    at,
                    anchor: Address {
                        world: frame.world_id,
                        block,
                    },
                    verified: None,
                });
                if at == FIRST && i32::from(block.low) + (LAST - FIRST) <= i32::from(u16::MAX) {
                    break;
                }
            }
        }
        Self(intervals)
    }

    /// Encode only from a live server frame. A small block, including one
    /// just across the inline threshold, keeps the old frame encoding.
    pub(super) fn marker(&self, dim: Dim, y: f64) -> Option<Tag> {
        if !maxless::covers(y) {
            return None;
        }
        self.0.iter().find_map(|interval| {
            if interval.dim != dim {
                return None;
            }
            let mut at = interval.anchor;
            at.block.low =
                u16::try_from(i32::from(at.block.low) + (y.floor() as i32 - interval.at)).ok()?;
            Some(at.tag())
        })
    }

    /// Compare small keys first. Even a file of unrelated references can
    /// cause at most one database check per *active* interval. Query only
    /// the trusted window's endpoint. A miss keeps the original tag inert.
    pub(super) fn project(
        &mut self,
        tag: &mut Tag,
        mut verify: impl FnMut(Dim, &Prefix, i32) -> bool,
    ) -> Option<Dim> {
        let saved = Address::read(tag.get(ORIGIN)?)?;
        let Tag::List(pos) = tag.get_mut("Pos")? else {
            return None;
        };
        let [Tag::Double(_), Tag::Double(y), Tag::Double(_)] = &mut pos[..] else {
            return None;
        };
        let local = f64::from_bits(*y);
        if !maxless::covers(local) {
            return None;
        }
        for interval in &mut self.0 {
            let here = interval.anchor;
            if here.world != saved.world || here.block.digest != saved.block.digest {
                continue;
            }
            let block = interval.at + i32::from(saved.block.low) - i32::from(here.block.low);
            if !(FIRST..=LAST).contains(&block) {
                continue;
            }
            let delta = block - local.floor() as i32;
            if delta % maxless::SLAB_HEIGHT != 0 {
                return None;
            }
            let placed = maxless::translated_y(local, delta);
            let (dim, at) = (interval.dim, interval.at);
            let valid = interval
                .verified
                .get_or_insert_with(|| verify(dim, &here.block, at));
            if !*valid {
                return None;
            }
            *y = placed.to_bits();
            if let Tag::Compound(fields) = tag {
                fields.remove(&DIMENSION.into());
            }
            return Some(interval.dim);
        }
        None
    }
}
