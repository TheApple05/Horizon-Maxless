//! A saved edit can occur long after a valid far tile reached a viewer.
//! This is a request to sample again, never terrain or permission to read
//! it. Speak only to a negotiated seat, in the order of its placements.
use super::{MAX_DISTANCE, Reader, Request, SIDE, Writer};
use crate::save::far_changes::{Changed, FarChanges};
use std::collections::HashSet;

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

/// Integrated viewers have an exact writer and need no wire history.
pub(super) fn local(log: &FarChanges, cursor: &mut u64) -> Option<[i32; 4]> {
    let Changed::Chunks(chunks) = changes(log, cursor)? else {
        return Some(ALL);
    };
    let mut out = None;
    for (x, z) in chunks {
        include(
            &mut out,
            bounds(x.saturating_mul(16), z.saturating_mul(16), 16),
        );
    }
    out
}

#[derive(Default)]
pub(super) struct Watch {
    // A receipt can leave the compression cache while a player is still
    // looking at its geometry. Keep only the footprint, never tile bytes.
    served: HashSet<(i32, i32, i32)>,
    cursor: Option<u64>,
    overflow: bool,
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
        let delta = changes(log, self.cursor.as_mut()?)?;
        let Changed::Chunks(chunks) = delta else {
            return Some(packet(marker, ALL));
        };
        let mut out = None;
        for (cx, cz) in chunks {
            let (Some(x), Some(z)) = (cx.checked_mul(16), cz.checked_mul(16)) else {
                continue;
            };
            let chunk = Request {
                id: 0,
                x,
                z,
                stride: 1,
                approximate: false,
            };
            if !chunk.allowed(distance, position) {
                continue;
            }
            if self.overflow {
                return Some(packet(marker, ALL));
            }
            let mut stride = 1;
            while stride <= MAX_DISTANCE as i32 {
                let size = stride * SIDE as i32;
                let (x, z) = (x.div_euclid(size) * size, z.div_euclid(size) * size);
                if self.served.contains(&(x, z, stride)) {
                    include(&mut out, bounds(x, z, size));
                    break;
                }
                stride *= 2;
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
        assert_eq!(local(&log, &mut local_at), Some([16, 0, 1040, 48]));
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
        assert_eq!(local(&log, &mut local_at), Some([-48, 0, 0, 48]));
        assert!(local(&log, &mut local_at).is_none());
        for _ in 0..=MAX_EDITS {
            log.test_save((12, 14));
        }
        assert_eq!(
            read(&watch.poll(&log, 7, 16, [0.; 3]).unwrap(), 7),
            Some(ALL)
        );
        assert!(watch.poll(&log, 7, 16, [0.; 3]).is_none());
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
