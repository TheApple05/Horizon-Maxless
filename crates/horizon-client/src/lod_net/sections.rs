//! Optional Maxless delta channel. A receipt names an entire, previously
//! delivered v1 tile on *one* connection. It is never an authorization. Only
//! after the ordinary seat has admitted and sampled the current tile do we
//! compare it with that receipt. A missing receipt costs one whole reply.
//! No client-supplied coordinates, hashes or revisions authorize saved data.
use super::{
    Column, MAX_REPLY, MAX_SPANS, Reader, Request, Result, SIDE, Span, Surface, Writer,
    decode_tile, encode_tile,
};
use crate::maxless::{BigInt, SHAPE, SLAB_HEIGHT, SLABS};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Weak},
};

const FULL: u64 = (1 << SLABS) - 1;
const BOTTOM: i32 = SHAPE.min_y;
const TOP: i32 = BOTTOM + SHAPE.height;
const CELLS: usize = SIDE * SIDE;
const DELTA: u8 = 2;
const ACCESS: u8 = 3;

/// A change of access follows the placement, on the game's ordered path.
/// A tile reply always has status 0, 1 or 2 after its request id.
pub(super) fn access(marker: i32, allowed: bool) -> Vec<u8> {
    let mut w = Writer::new();
    w.varint(0);
    w.u8(ACCESS);
    w.i32(marker);
    w.bool(allowed);
    w.data
}

pub(super) fn read_access(data: &[u8]) -> Option<(i32, bool)> {
    let [0, ACCESS, a, b, c, d, allowed @ 0..=1] = data else {
        return None;
    };
    Some((i32::from_be_bytes([*a, *b, *c, *d]), *allowed == 1))
}

pub(crate) fn is_delta(data: &[u8]) -> bool {
    let mut r = Reader::new(data);
    r.varint().is_ok() && r.u8().ok() == Some(DELTA)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key(i32, i32, i32, bool);

impl From<Request> for Key {
    fn from(r: Request) -> Self {
        Self(r.x, r.z, r.stride, r.approximate)
    }
}

/// Identity by Arc, including when a slot or a teleport id is reused. The
/// local offset is only for a short chain of overlapping, confirmed frames.
/// The arbitrary-precision origin is stored once per frame, never per tile.
pub(super) struct Frame {
    pub id: i32,
    pub origin: BigInt,
    offset: i64,
}

pub(super) struct Base<T> {
    pub receipt: u32,
    pub dy: i32,
    pub tile: T,
}

struct Entry<T> {
    receipt: u32,
    at: i64,
    tile: T,
    charge: usize,
    age: u64,
}

/// Both endpoints keep a bounded private history. A client's entries use
/// local biome indices, a server's entries are the compact v1 tile bytes.
pub(super) struct History<T> {
    pub frame: Option<Arc<Frame>>,
    entries: HashMap<Key, Entry<T>>,
    order: BTreeMap<u64, Key>,
    clock: u64,
    bytes: usize,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            frame: None,
            entries: HashMap::new(),
            order: BTreeMap::new(),
            clock: 0,
            bytes: 0,
        }
    }
}

impl<T: Clone> History<T> {
    pub fn place(&mut self, id: i32, origin: &BigInt, continuous: bool) {
        let offset = self.frame.as_ref().filter(|_| continuous).and_then(|old| {
            let dy = i32::try_from(origin - &old.origin).ok()?;
            if dy.unsigned_abs() >= SHAPE.height as u32 || dy % SLAB_HEIGHT != 0 {
                return None;
            }
            old.offset.checked_add(i64::from(dy))
        });
        if offset.is_none() {
            *self = Self::default();
        }
        self.frame = Some(Arc::new(Frame {
            id,
            origin: origin.clone(),
            offset: offset.unwrap_or_default(),
        }));
    }

    pub fn current(&self, frame: &Arc<Frame>) -> bool {
        self.frame.as_ref().is_some_and(|f| Arc::ptr_eq(f, frame))
    }

    /// A revoked view or a cancelled sampler loses its history. Retain the
    /// marker for re-enabling far terrain within this placement.
    pub fn discard(&mut self) {
        let frame = self.frame.take();
        *self = Self::default();
        if let Some(frame) = frame {
            self.place(frame.id, &frame.origin, false);
        }
    }

    pub fn base(&self, request: Request) -> Option<Base<T>> {
        let e = self.entries.get(&request.into())?;
        let dy = i32::try_from(self.frame.as_ref()?.offset.checked_sub(e.at)?).ok()?;
        (dy.unsigned_abs() < SHAPE.height as u32).then(|| Base {
            receipt: e.receipt,
            dy,
            tile: e.tile.clone(),
        })
    }

    pub fn keep(&mut self, request: Request, tile: T, bytes: usize, limit: usize) {
        let Some(frame) = &self.frame else { return };
        let key = Key::from(request);
        if let Some(old) = self.entries.remove(&key) {
            self.order.remove(&old.age);
            self.bytes -= old.charge;
        }
        // Include both map entries, the shared allocation and bookkeeping,
        // including for known-empty tiles. Never pin a save or a generator.
        let charge = bytes.saturating_add(256);
        if charge > limit {
            return;
        }
        while self.bytes > limit - charge {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest) {
                self.bytes -= old.charge;
            }
        }
        self.clock += 1;
        self.bytes += charge;
        self.order.insert(self.clock, key);
        self.entries.insert(
            key,
            Entry {
                receipt: request.id,
                at: frame.offset,
                tile,
                charge,
                age: self.clock,
            },
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Query {
    pub marker: i32,
    pub receipt: Option<u32>,
}

impl Query {
    pub fn encode(self, request: Request) -> Vec<u8> {
        let mut w = Writer::new();
        w.i32(self.marker);
        w.bool(self.receipt.is_some());
        if let Some(id) = self.receipt {
            w.u32(id);
        }
        w.bytes(&request.encode());
        w.data
    }

    pub fn decode(data: &[u8]) -> Result<(Self, Request)> {
        let mut r = Reader::new(data);
        let marker = r.i32()?;
        let receipt = r.bool()?.then(|| r.u32()).transpose()?;
        let request = Request::decode(r.rest())?;
        Ok((Self { marker, receipt }, request))
    }
}

fn overlap(dy: i32) -> u64 {
    let steps = dy.unsigned_abs() / SLAB_HEIGHT as u32;
    if dy >= 0 {
        FULL >> steps
    } else {
        (FULL << steps) & FULL
    }
}

fn shifted(mut s: Surface, dy: i32) -> Surface {
    s.height -= dy;
    if let Some((y, _)) = &mut s.water {
        *y -= dy;
    }
    s
}

/// Split only at slab boundaries. Clip to the current frame before
/// narrowing to i16. Equality includes biome, material and packed light.
fn parts(spans: &[Span], dy: i32) -> impl Iterator<Item = (usize, Span)> + '_ {
    spans.iter().flat_map(move |span| {
        let low = (i32::from(span.min) - dy).max(BOTTOM);
        let high = (i32::from(span.max) - dy).min(TOP);
        let first = (low - BOTTOM) / SLAB_HEIGHT;
        let end = (high - BOTTOM + SLAB_HEIGHT - 1) / SLAB_HEIGHT;
        (first..end).map(move |i| {
            let bottom = BOTTOM + i * SLAB_HEIGHT;
            (
                i as usize,
                Span {
                    min: low.max(bottom) as i16,
                    max: high.min(bottom + SLAB_HEIGHT) as i16,
                    ..*span
                },
            )
        })
    })
}

fn changed(old: &Column, new: &Column, dy: i32) -> u64 {
    let mut a = parts(old.spans.as_slice(), dy).peekable();
    let mut b = parts(new.spans.as_slice(), 0).peekable();
    let mut mask = 0;
    loop {
        let n = a
            .peek()
            .map_or(SLABS, |x| x.0)
            .min(b.peek().map_or(SLABS, |x| x.0));
        if n == SLABS {
            return mask;
        }
        if a.next_if(|x| x.0 == n) != b.next_if(|x| x.0 == n) {
            mask |= 1 << n;
        }
    }
}

fn valid(columns: &[Column]) -> bool {
    columns.len() == CELLS
        && columns.iter().all(|col| {
            col.spans
                .iter()
                .all(|s| i32::from(s.min) >= BOTTOM && i32::from(s.max) <= TOP)
        })
}

/// Surface is a summary of the entire column, not just its highest span.
/// Signal independent replacements (including deletions) with one bit each.
pub(super) fn delta(
    request: Request,
    frame: &Frame,
    old: &Base<Weak<super::cache::Receipt>>,
    tile: &[u8],
    names: &[String],
    indices: &HashMap<String, u16>,
) -> Option<Vec<u8>> {
    let prior = old.tile.upgrade()?;
    let before = decode_tile(&prior.read()?, indices, u32::MAX).ok()??;
    let now = decode_tile(tile, indices, u32::MAX).ok()??;
    if !valid(&before) || !valid(&now) {
        return None;
    }
    let mut replace = FULL ^ overlap(old.dy);
    let mut surfaces = [0u8; CELLS / 8];
    for (i, (a, b)) in before.iter().zip(&now).enumerate() {
        replace |= changed(a, b, old.dy);
        if a.surface.map(|s| shifted(s, old.dy)) != b.surface {
            surfaces[i / 8] |= 1 << (i % 8);
        }
    }
    if replace == FULL {
        return None;
    }
    let mut patch = Vec::with_capacity(CELLS);
    let mut body = false;
    for (i, col) in now.iter().enumerate() {
        let mut out = Column::default();
        if surfaces[i / 8] & (1 << (i % 8)) != 0 {
            out.surface = col.surface;
        }
        for (section, span) in parts(col.spans.as_slice(), 0) {
            if replace & (1 << section) != 0 {
                out.push(span);
            }
        }
        body |= !out.spans.is_empty() || out.surface.is_some();
        patch.push(out);
    }
    // A noncanonical source may contain adjacent equal runs. If section
    // joining would change the v1 result, use the original reply verbatim.
    if compose(
        before.iter().map(|c| (c.surface, c.spans.as_slice())),
        old.dy,
        replace,
        &surfaces,
        &patch,
    )
    .as_deref()
        != Some(now.as_slice())
    {
        return None;
    }
    let mut w = Writer::new();
    w.varint(request.id as i32);
    w.u8(DELTA);
    w.i32(frame.id);
    w.u32(old.receipt);
    w.i32(old.dy);
    w.i64(replace as i64);
    let has_surface = surfaces.iter().any(|&n| n != 0);
    w.bool(has_surface);
    if has_surface {
        w.bytes(&surfaces);
    }
    w.bool(body);
    if body {
        let data = encode_tile(Some(&patch), names);
        if data.first() != Some(&0) {
            return None;
        }
        w.bytes(&data);
    }
    (w.data.len() <= MAX_REPLY).then_some(w.data)
}

fn compose<'a>(
    old: impl ExactSizeIterator<Item = (Option<Surface>, &'a [Span])>,
    dy: i32,
    replace: u64,
    surfaces: &[u8; CELLS / 8],
    patch: &[Column],
) -> Option<Vec<Column>> {
    if old.len() != CELLS
        || !valid(patch)
        || replace & !FULL != 0
        || (replace | overlap(dy)) != FULL
    {
        return None;
    }
    let mut total = 0;
    let mut result = Vec::with_capacity(CELLS);
    for (i, ((surface, spans), b)) in old.zip(patch).enumerate() {
        if spans
            .iter()
            .any(|s| i32::from(s.min) < BOTTOM || i32::from(s.max) > TOP)
        {
            return None;
        }
        let surface = if surfaces[i / 8] & (1 << (i % 8)) != 0 {
            b.surface
        } else {
            if b.surface.is_some() {
                return None;
            }
            surface.map(|s| shifted(s, dy))
        };
        if surface.is_some_and(|s| {
            !super::HEIGHTS.contains(&s.height)
                || s.water.is_some_and(|(y, _)| !super::HEIGHTS.contains(&y))
        }) {
            return None;
        }
        let mut col = Column {
            surface,
            ..Column::default()
        };
        let mut kept = parts(spans, dy)
            .filter(|(n, _)| replace & (1 << n) == 0)
            .peekable();
        for (n, s) in parts(b.spans.as_slice(), 0) {
            if replace & (1 << n) == 0 {
                return None;
            }
            while let Some((_, span)) = kept.next_if(|x| x.0 < n) {
                col.push(span);
            }
            col.push(s);
        }
        for (_, s) in kept {
            col.push(s);
        }
        total += col.spans.len();
        if total > MAX_SPANS {
            return None;
        }
        result.push(col);
    }
    Some(result)
}

pub(super) fn apply(
    data: &[u8],
    frame: &Frame,
    old: &Base<Arc<crate::lod::TileColumns>>,
    biomes: &HashMap<String, u16>,
    states: u32,
) -> Option<(Vec<Column>, u32)> {
    if data.len() > MAX_REPLY {
        return None;
    }
    let mut r = Reader::new(data);
    r.varint().ok()?;
    if r.u8().ok()? != DELTA
        || r.i32().ok()? != frame.id
        || r.u32().ok()? != old.receipt
        || r.i32().ok()? != old.dy
    {
        return None;
    }
    let replace = r.i64().ok()? as u64;
    let mut surfaces = [0; CELLS / 8];
    if r.bool().ok()? {
        surfaces.copy_from_slice(r.bytes(CELLS / 8).ok()?);
    }
    let patch = if r.bool().ok()? {
        decode_tile(r.rest(), biomes, states).ok()??
    } else if r.remaining() == 0 {
        vec![Column::default(); CELLS]
    } else {
        return None;
    };
    let columns = compose(old.tile.cells(), old.dy, replace, &surfaces, &patch)?;
    Some((columns, replace.count_ones()))
}
