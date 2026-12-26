//! A saved edit can occur long after a valid far tile reached a viewer.
//! This is a request to sample again, never terrain or permission to read
//! it. Speak only to a negotiated seat, in the order of its placements.
use super::{MAX_DISTANCE, Reader, Request, SIDE, Writer};
use crate::save::far_changes::{Changed, FarChanges};
use std::collections::{HashMap, HashSet};

const DIRTY: u8 = 6;
const MAX_TRACKED: usize = 8192;
const MAX_EDITS: u64 = 2048;
// Leave room for cell padding on both ends in the renderer. This interval
// comfortably includes all playable X/Z, even on an unbounded Y world.
const LIMIT: i32 = 1 << 30;
const ALL: [i32; 4] = [-LIMIT, -LIMIT, LIMIT, LIMIT];

fn include(bounds: &mut Option<[i32; 4]>, area: [i32; 4]) {
    let old = bounds.get_or_insert(area);
    old[0] = old[0].min(area[0]);
    old[1] = old[1].min(area[1]);
    old[2] = old[2].max(area[2]);
    old[3] = old[3].max(area[3]);
}

fn changes(log: &FarChanges, cursor: &mut u64) -> Option<Changed> {
    let end = log.end();
    if *cursor == end {
        return None;
    }
    if end.saturating_sub(*cursor) > MAX_EDITS {
        *cursor = end;
        return Some(Changed::All);
    }
    Some(log.since(cursor))
}

fn bounds(x: i32, z: i32, size: i32) -> [i32; 4] {
    [x, z, x.saturating_add(size), z.saturating_add(size)].map(|n| n.clamp(-LIMIT, LIMIT))
}

/// Keep unrelated lit observations between sparse local writes. Cap the
/// number of renderer refresh walks, falling back to the original envelope
/// for a large burst. Remote viewers still receive one negotiated notice.
pub(super) fn local(log: &FarChanges, cursor: &mut u64) -> Option<Vec<[i32; 4]>> {
    const MAX_AREAS: usize = 4;
    let Changed::Chunks(mut chunks) = changes(log, cursor)? else {
        return Some(vec![ALL]);
    };
    chunks.sort_unstable_by_key(|&(x, z)| (z, x));
    chunks.dedup();
    let mut areas: Vec<[i32; 4]> = Vec::new();
    let mut envelope = None;
    for (x, z) in chunks {
        let area = bounds(x.saturating_mul(16), z.saturating_mul(16), 16);
        include(&mut envelope, area);
        if let Some(last) = areas.last_mut()
            && last[1] == area[1]
            && last[2] == area[0]
        {
            last[2] = area[2];
        } else if areas.len() <= MAX_AREAS {
            areas.push(area);
        }
    }
    if areas.len() > MAX_AREAS {
        return envelope.map(|area| vec![area]);
    }
    (!areas.is_empty()).then_some(areas)
}

#[derive(Default)]
pub(super) struct Watch {
    // A receipt can leave the compression cache while a player is still
    // looking at its geometry. Keep only the footprint, never tile bytes.
    served: HashSet<(i32, i32, i32)>,
    cursor: Option<u64>,
    overflow: bool,
    // The viewer may return to previously delivered terrain before
    // its local cache expires. Hold only affected footprints until the
    // corresponding chunk is in range again. Dropped with the placement.
    away: HashMap<(i32, i32), [i32; 4]>,
    position: (f64, f64, u32),
}

impl Watch {
    pub fn sent(&mut self, request: Request, sampled_at: Option<u64>) {
        let Some(at) = sampled_at else { return };
        self.cursor.get_or_insert(at);
        if self.overflow {
            return;
        }
        self.served.insert((request.x, request.z, request.stride));
        if self.served.len() > MAX_TRACKED {
            self.overflow = true;
            self.served = HashSet::new();
        }
    }

    fn delivered(&self, x: i32, z: i32) -> Option<[i32; 4]> {
        if self.overflow {
            return Some(ALL);
        }
        let mut stride = 1;
        while stride <= MAX_DISTANCE as i32 {
            let size = stride * SIDE as i32;
            let (x, z) = (x.div_euclid(size) * size, z.div_euclid(size) * size);
            if self.served.contains(&(x, z, stride)) {
                return Some(bounds(x, z, size));
            }
            stride *= 2;
        }
        None
    }

    /// One bounded notice for the tick. Only mention previously served
    /// tiles still in reach, at the finest resolution the player obtained.
    /// A missing history can request a general recheck without coordinates.
    pub fn poll(
        &mut self,
        log: &FarChanges,
        marker: i32,
        distance: u32,
        position: [f64; 3],
    ) -> Option<Vec<u8>> {
        let delta = changes(log, self.cursor.as_mut()?);
        let in_range = |x, z| {
            Request {
                id: 0,
                x,
                z,
                stride: 1,
                approximate: false,
            }
            .allowed(distance, position)
        };
        let mut out = None;
        let next = (position[0], position[2], distance);
        if self.position != next {
            self.position = next;
            if !self.away.is_empty() {
                self.away.retain(|&(x, z), area| {
                    if !in_range(x, z) {
                        return true;
                    }
                    include(&mut out, *area);
                    false
                });
            }
        }
        if out == Some(ALL) {
            self.away.clear();
            return Some(packet(marker, ALL));
        }
        let Some(delta) = delta else {
            return out.map(|area| packet(marker, area));
        };
        let Changed::Chunks(chunks) = delta else {
            self.away.clear();
            return Some(packet(marker, ALL));
        };
        for (cx, cz) in chunks {
            let (Some(x), Some(z)) = (cx.checked_mul(16), cz.checked_mul(16)) else {
                continue;
            };
            let Some(area) = self.delivered(x, z) else {
                continue;
            };
            if in_range(x, z) {
                if area == ALL {
                    self.away.clear();
                    return Some(packet(marker, ALL));
                }
                include(&mut out, area);
            } else if self.away.len() < MAX_EDITS as usize {
                self.away.insert((x, z), area);
            } else if !self.away.contains_key(&(x, z)) {
                // Same conservative fallback as a missing change log.
                // Do not send any out-of-range coordinates.
                self.away.clear();
                return Some(packet(marker, ALL));
            }
        }
        out.map(|r| packet(marker, r))
    }
}

fn packet(marker: i32, area: [i32; 4]) -> Vec<u8> {
    let mut w = Writer::new();
    w.varint(0);
    w.u8(DIRTY);
    w.i32(marker);
    for n in area {
        w.i32(n);
    }
    w.data
}

pub(super) fn read(data: &[u8], marker: i32) -> Option<[i32; 4]> {
    let [0, DIRTY, rest @ ..] = data else {
        return None;
    };
    let mut r = Reader::new(rest);
    if r.i32().ok()? != marker {
        return None;
    }
    let area = [r.i32().ok()?, r.i32().ok()?, r.i32().ok()?, r.i32().ok()?];
    (r.remaining() == 0
        && area[0] < area[2]
        && area[1] < area[3]
        && area
            .iter()
            .all(|n| (-LIMIT..=LIMIT).contains(n) && n % 16 == 0))
    .then_some(area)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxless::BigInt;

    #[test]
    fn maxless_sections_only_dirty_deliveries_in_this_view_and_reach() {
        let log = FarChanges::default();
        let mut local_at = 0;
        let mut watch = Watch::default();
        let send = |x, z, stride| Request {
            id: 7,
            x,
            z,
            stride,
            approximate: false,
        };
        watch.sent(send(-64, 0, 4), Some(0));
        watch.sent(send(-16, 0, 1), Some(0));
        watch.sent(send(1024, 0, 1), Some(0));
        log.test_save((1, 2));
        log.test_save((64, 0));
        assert!(watch.poll(&log, 7, 16, [0.; 3]).is_none());
        assert_eq!(
            local(&log, &mut local_at),
            Some(vec![[1024, 0, 1040, 16], [16, 32, 32, 48]])
        );
        log.test_save((-1, 0));
        let packet = watch.poll(&log, 7, 16, [0.; 3]).unwrap();
        assert_eq!(read(&packet, 7), Some([-16, 0, 0, 16]));
        assert_eq!(read(&packet, 8), None);
        assert!(watch.poll(&log, 7, 16, [0.; 3]).is_none());
        log.test_save((-3, 2));
        assert_eq!(
            read(&watch.poll(&log, 7, 16, [0.; 3]).unwrap(), 7),
            Some([-64, 0, 0, 64])
        );
        assert_eq!(
            local(&log, &mut local_at),
            Some(vec![[-16, 0, 0, 16], [-48, 32, -32, 48]])
        );
        assert!(local(&log, &mut local_at).is_none());
        for _ in 0..=MAX_EDITS {
            log.test_save((12, 14));
        }
        assert_eq!(local(&log, &mut local_at), Some(vec![ALL]));
        assert_eq!(
            read(&watch.poll(&log, 7, 16, [0.; 3]).unwrap(), 7),
            Some(ALL)
        );
        assert!(watch.poll(&log, 7, 16, [0.; 3]).is_none());
    }

    #[test]
    fn maxless_sparse_saves_leave_the_lit_river_between_them_alone() {
        let log = FarChanges::default();
        let mut at = 0;
        for x in [8, -8, -9, 8] {
            log.test_save((x, 9));
        }
        assert_eq!(
            local(&log, &mut at),
            Some(vec![[-144, 144, -112, 160], [128, 144, 144, 160]])
        );
        for z in 0..8 {
            log.test_save((1, z));
        }
        assert_eq!(local(&log, &mut at), Some(vec![[16, 0, 32, 128]]));
        assert_eq!(local(&log, &mut at), None);
    }

    #[test]
    fn maxless_sections_refresh_a_cached_tile_when_the_viewer_returns() {
        let log = FarChanges::default();
        let mut watch = Watch::default();
        let home = [-1023.5, 0., 0.5];
        let away = [1024., 0., 0.];
        let request = Request {
            id: 3,
            x: -1024,
            z: 0,
            stride: 2,
            approximate: false,
        };
        assert!(request.allowed(16, home));
        assert!(!request.allowed(16, away));
        watch.sent(request, Some(log.end()));
        // The client can still hold the tile for a return trip. Changing
        // it offscreen must neither disclose a location nor lose the edit.
        log.test_save((-63, 0));
        log.test_save((-63, 0));
        log.test_save((-58, 0));
        assert!(watch.poll(&log, 7, 16, away).is_none());
        assert!(watch.poll(&log, 7, 16, away).is_none());
        let notice = watch
            .poll(&log, 7, 16, home)
            .expect("missed a saved edit on return");
        assert_eq!(read(&notice, 7), Some([-1024, 0, -992, 32]));
        assert!(watch.poll(&log, 7, 16, home).is_none());
        assert!(watch.poll(&log, 7, 16, away).is_none());
        assert!(watch.poll(&log, 7, 16, home).is_none());
    }

    #[test]
    fn maxless_sections_bound_saved_edits_that_wait_for_a_return() {
        let log = FarChanges::default();
        let mut watch = Watch::default();
        let write = |watch: &mut Watch, i: i32| {
            let x = 2048 + i;
            watch.sent(
                Request {
                    id: 3,
                    x: x * 16,
                    z: 0,
                    stride: 1,
                    approximate: false,
                },
                Some(log.end()),
            );
            log.test_save((x, 0));
            watch.poll(&log, 7, 16, [0.; 3])
        };
        for i in 0..MAX_EDITS as i32 {
            assert!(write(&mut watch, i).is_none());
        }
        assert!(write(&mut watch, 0).is_none(), "duplicate at capacity");
        let notice = write(&mut watch, MAX_EDITS as i32).unwrap();
        assert_eq!(read(&notice, 7), Some(ALL));
        assert!(watch.away.is_empty());
        assert!(watch.poll(&log, 7, 16, [32768., 0., 0.]).is_none());
    }

    #[test]
    fn maxless_sections_ignore_retired_or_revoked_save_notices() {
        let inbox = super::super::Inbox::default();
        let b = BigInt::from(1) << 207usize;
        let area = [-32, 0, 0, 48];
        let msg = packet(7, area);
        inbox.placement(7, &b, false);
        assert_eq!(inbox.section_changes(&msg), Some(area));
        assert_eq!(inbox.section_changes(&msg[1..]), None);
        assert_eq!(inbox.section_changes(&msg[..msg.len() - 1]), None);
        assert_eq!(
            inbox.section_changes(&packet(7, [0, 0, i32::MAX, 16])),
            None
        );
        assert_eq!(inbox.section_changes(&packet(7, [-1, 0, 16, 16])), None);
        assert_eq!(inbox.section_changes(&packet(7, [0, 0, 0, 16])), None);
        inbox.placement(8, &(&b + 128_i32), true);
        assert_eq!(inbox.section_changes(&msg), None);
        assert_eq!(inbox.section_changes(&packet(8, area)), Some(area));
        assert_eq!(
            inbox.section_access(&super::super::sections::access(8, false)),
            Some(false)
        );
        assert_eq!(inbox.section_changes(&packet(8, area)), None);
    }
}
