//! During a confirmed rebase the server may let one viewer continue
//! displaying an unchanged subset of its previous frame. The message
//! never authorizes reading a tile or extending the server's offer.
use super::{MAX_DISTANCE, Reader, Request, Writer, sections::Frame};
use crate::{
    maxless::{BigInt, SHAPE, SLAB_HEIGHT, terrain::NaturalGrids},
    save::{
        SaveDir,
        far_changes::{Changed, FarChanges},
    },
};
use std::sync::{Arc, Weak};

const OVERLAP: u8 = 4;
const WITHDRAW: u8 = 5;
// Bound tick work on a long-lived view. Lost history, a busy writer or
// an uncertain handoff falls back to the authorized tile path.
const MAX_CHANGES: u64 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowOverlap {
    from: i32,
    to: i32,
    pub shift: i32,
    pub center: (i32, i32),
    // Largest changed radius in chunk coordinates. -1 means no changes.
    exclude: i32,
    // Bound the diagonal extent too. A write three chunks north cannot
    // invalidate all four corners just outside a circular four-chunk view.
    diagonal: i32,
}

pub(super) fn step(old: &Frame, origin: &BigInt) -> Option<(i32, i32)> {
    let dy = i32::try_from(origin - &old.origin).ok()?;
    (dy != 0 && dy.unsigned_abs() <= 128 && dy % SLAB_HEIGHT == 0).then_some((old.id, dy))
}

fn chunk_center([x, _, z]: [f64; 3]) -> (i32, i32) {
    (x.floor() as i32 >> 4, z.floor() as i32 >> 4)
}

impl WindowOverlap {
    fn exclude_writes(&mut self, log: &FarChanges, mut since: u64) -> Option<u64> {
        if log.end().checked_sub(since)? > MAX_CHANGES {
            return None;
        }
        let Changed::Chunks(changes) = log.since(&mut since) else {
            return None;
        };
        for (x, z) in changes {
            let dx = self.center.0.abs_diff(x);
            let dz = self.center.1.abs_diff(z);
            let radius = dx.max(dz);
            if radius >= MAX_DISTANCE {
                return None;
            }
            self.exclude = self.exclude.max(radius as i32);
            self.diagonal = self.diagonal.max((dx + dz) as i32);
        }
        Some(since)
    }

    /// A later save inside the hole already removed at confirmation
    /// cannot affect a retained face. Never move the cursor on failure.
    fn still_valid(self, log: &FarChanges, since: &mut u64) -> bool {
        if log.end() == *since {
            return true;
        }
        let mut checked = self;
        if let Some(now) = checked.exclude_writes(log, *since)
            && checked == self
        {
            *since = now;
            return true;
        }
        false
    }

    fn encode(self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(0);
        w.u8(OVERLAP);
        for n in [
            self.from,
            self.to,
            self.shift,
            self.center.0,
            self.center.1,
            self.exclude,
        ] {
            w.i32(n);
        }
        // Only a tighter diagonal needs the optional word. An earlier
        // section client rejects a longer grant and takes fresh tiles.
        if self.diagonal < 2 * self.exclude {
            w.i32(self.diagonal);
        }
        w.data
    }

    pub(super) fn decode(data: &[u8], to: i32, link: (i32, i32)) -> Option<Self> {
        let [0, OVERLAP, rest @ ..] = data else {
            return None;
        };
        let mut r = Reader::new(rest);
        let mut grant = Self {
            from: r.i32().ok()?,
            to: r.i32().ok()?,
            shift: r.i32().ok()?,
            center: (r.i32().ok()?, r.i32().ok()?),
            exclude: r.i32().ok()?,
            diagonal: -1,
        };
        if (grant.from, grant.shift) != link
            || grant.to != to
            || !(-1..MAX_DISTANCE as i32).contains(&grant.exclude)
        {
            return None;
        }
        if grant.exclude >= 0 {
            let square = 2 * grant.exclude;
            grant.diagonal = if r.remaining() == 0 {
                // An older server granted only the stricter square.
                square
            } else {
                let sum = r.i32().ok()?;
                if !(grant.exclude..square).contains(&sum) {
                    return None;
                }
                sum
            };
        }
        (r.remaining() == 0).then_some(grant)
    }

    /// The old mesh must lie strictly inside the common height range.
    /// Boundary faces, neighboring columns and touched chunks are rebuilt.
    pub fn covers(&self, tile: [i32; 2], level: u8, heights: [f32; 2], distance: u32) -> bool {
        let lo = SHAPE.min_y + self.shift.max(0);
        let hi = SHAPE.min_y + SHAPE.height + self.shift.min(0);
        if !(heights[0] > lo as f32 && heights[1] < hi as f32 && heights[0] <= heights[1])
            || level > MAX_DISTANCE.ilog2() as u8
        {
            return false;
        }
        let stride = 1_i32 << level;
        let [Some(x), Some(z)] = tile.map(|v| v.checked_mul(stride * 16)) else {
            return false;
        };
        let (cx, cz) = self.center;
        // An adjacent tile supplies the border samples used by side faces.
        // Distance from the center to the full 3 x 3 dependency footprint.
        // The minimum on each axis is attained at the same nearest point.
        let gap = |lo: i32, c: i32| {
            let d = i64::from(lo >> 4) - i64::from(c);
            let stride = i64::from(stride);
            (d - stride).max(1 - d - stride * 2).max(0)
        };
        let dx = gap(x, cx);
        let dz = gap(z, cz);
        if dx.max(dz) <= i64::from(self.exclude) && dx + dz <= i64::from(self.diagonal) {
            return false;
        }
        let center = [f64::from(cx) * 16. + 8., 0., f64::from(cz) * 16. + 8.];
        let request = Request {
            id: 0,
            x,
            z,
            stride,
            approximate: false,
        };
        // Stay inside the actual offer even at the opposite corner of the
        // player's chunk. Do not spend the ordinary request's travel slack.
        request.allowed(distance.min(MAX_DISTANCE), center)
            && request.gap_squared(center)
                <= (f64::from(distance.min(MAX_DISTANCE).saturating_sub(1)) * 16.).powi(2)
    }
}

/// The host already obtains each source directly from its server. Retain
/// only the change log and weak identities. No packets or writer handles
/// are needed to validate a continuous hop on a published world.
#[derive(Clone)]
pub struct IntegratedView {
    owner: Weak<NaturalGrids>,
    scope: Weak<()>,
    log: Arc<FarChanges>,
    // Retain the initial cursor for the next rebase. Advancing a
    // presentation lease cannot erase writes from the next comparison.
    began: u64,
    // Independent of the handoff cursor, including after a lease retires.
    sampled: u64,
    display: Option<(WindowOverlap, u64)>,
}

impl IntegratedView {
    pub fn new(save: &SaveDir, scope: &Arc<()>) -> Option<Self> {
        let owner = Arc::downgrade(save.maxless_store()?.natural.as_ref()?);
        let log = save.far_change_log();
        let began = log.end();
        Some(Self {
            owner,
            scope: Arc::downgrade(scope),
            began,
            sampled: began,
            display: None,
            log,
        })
    }

    pub fn saved_changes(&mut self) -> Option<Vec<[i32; 4]>> {
        self.scope.upgrade()?;
        super::changes::local(&self.log, &mut self.sampled)
    }

    pub fn current(&mut self) -> bool {
        if self.scope.strong_count() == 0 {
            return false;
        }
        match &mut self.display {
            Some((grant, since)) => grant.still_valid(&self.log, since),
            None => self.log.end() == self.began,
        }
    }

    /// Caller has already paired the exact old and new origins with their
    /// player placements. Only unchanged rows of the central frame qualify.
    pub fn overlap(&mut self, old: &Self, shift: i32, center: (i32, i32)) -> Option<WindowOverlap> {
        if !self.current()
            || !Weak::ptr_eq(&self.owner, &old.owner)
            || self.owner.strong_count() == 0
            || shift == 0
            || shift.unsigned_abs() > 128
            || shift % SLAB_HEIGHT != 0
        {
            return None;
        }
        let mut grant = WindowOverlap {
            from: 0,
            to: 0,
            shift,
            center,
            exclude: -1,
            diagonal: -1,
        };
        grant.exclude_writes(&old.log, old.began)?;
        let since = grant.exclude_writes(&self.log, 0)?;
        self.display = Some((grant, since));
        Some(grant)
    }
}

/// A weak generator identity ties the two saves to one world, recipe,
/// palette and anchor. It never keeps a writer or a simulation alive.
pub(super) struct Departure {
    owner: Weak<NaturalGrids>,
    grant: WindowOverlap,
}

impl Departure {
    pub fn leave(
        from: &Frame,
        target: &BigInt,
        position: [f64; 3],
        save: &SaveDir,
        since: u64,
    ) -> Option<Self> {
        let (from, shift) = step(from, target)?;
        let owner = Arc::downgrade(save.maxless_store()?.natural.as_ref()?);
        let mut grant = WindowOverlap {
            from,
            to: 0,
            shift,
            center: chunk_center(position),
            exclude: -1,
            diagonal: -1,
        };
        grant.exclude_writes(save.far_changes(), since)?;
        Some(Self { owner, grant })
    }

    pub fn confirm(
        mut self,
        to: &Frame,
        position: [f64; 3],
        save: &SaveDir,
        distance: u32,
    ) -> Option<(Vec<u8>, Lease)> {
        if self.grant.center != chunk_center(position)
            || !Weak::ptr_eq(
                &self.owner,
                &Arc::downgrade(save.maxless_store()?.natural.as_ref()?),
            )
        {
            return None;
        }
        let since = self.grant.exclude_writes(save.far_changes(), 0)?;
        if self.grant.exclude >= distance.min(MAX_DISTANCE) as i32 {
            return None;
        }
        self.grant.to = to.id;
        let lease = Lease {
            grant: self.grant,
            since,
            until: std::time::Instant::now() + std::time::Duration::from_secs(6),
        };
        Some((self.grant.encode(), lease))
    }
}

/// A newly saved footprint outside the exclusion must retire the temporary
/// image, even while the client's replacement requests are still in flight.
pub(super) struct Lease {
    grant: WindowOverlap,
    since: u64,
    until: std::time::Instant,
}

impl Lease {
    pub fn withdraw(&mut self, save: Option<&SaveDir>) -> Option<Vec<u8>> {
        if let Some(save) = save
            && std::time::Instant::now() < self.until
            && self.grant.still_valid(save.far_changes(), &mut self.since)
        {
            return None;
        }
        let mut w = Writer::new();
        w.u8(0);
        w.u8(WITHDRAW);
        w.i32(self.grant.to);
        Some(w.data)
    }
}

pub(super) fn withdrawn(data: &[u8], marker: i32) -> bool {
    matches!(data, [0, WITHDRAW, rest @ ..] if rest == marker.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxless_overlap_ignores_only_writes_inside_the_already_excluded_square() {
        let scope = Arc::new(());
        let log = Arc::new(FarChanges::default());
        let grant = WindowOverlap {
            from: 0,
            to: 1,
            shift: 128,
            center: (-2, 7),
            exclude: 2,
            diagonal: 4,
        };
        let mut view = IntegratedView {
            owner: Weak::new(),
            scope: Arc::downgrade(&scope),
            log: log.clone(),
            began: 0,
            sampled: 0,
            display: Some((grant, 0)),
        };
        let mut remote = 0;
        for chunk in [(-2, 7), (-4, 9), (0, 5)] {
            log.test_save(chunk);
            assert!(view.current());
            assert!(grant.still_valid(&log, &mut remote));
        }
        assert_eq!(
            view.saved_changes(),
            Some(vec![
                [0, 80, 16, 96],
                [-32, 112, -16, 128],
                [-64, 144, -48, 160]
            ])
        );
        assert_eq!(view.saved_changes(), None);
        assert_eq!(view.began, 0);
        assert_eq!(remote, 3);
        let mut unscoped = view.clone();
        log.test_save((-5, 7));
        assert!(!view.current());
        assert!(!view.current());
        assert!(!grant.still_valid(&log, &mut remote));
        assert_eq!(remote, 3);
        unscoped.display = Some((grant, log.end()));
        assert!(unscoped.current());
        drop(scope);
        assert!(!unscoped.current());
    }

    #[test]
    fn maxless_overlap_keeps_only_the_unwritten_corners_and_rechecks_new_diagonals() {
        let log = FarChanges::default();
        let mut grant = WindowOverlap {
            from: 2,
            to: 3,
            shift: 64,
            center: (0, 0),
            exclude: -1,
            diagonal: -1,
        };
        // Writes from the river crossing. The near radius excludes (4,4).
        for key in [(-3, -1), (-2, -3), (0, 0), (2, 0)] {
            log.test_save(key);
        }
        let mut cursor = grant.exclude_writes(&log, 0).unwrap();
        assert_eq!((grant.exclude, grant.diagonal), (3, 5));
        let wire = grant.encode();
        let read = |b: &[u8]| WindowOverlap::decode(b, 3, (2, 64));
        assert_eq!(read(&wire), Some(grant));
        let old = read(&wire[..wire.len() - 4]).unwrap();
        let corner = [-65., -64.];
        for x in [-4, 4] {
            for z in [-4, 4] {
                assert!(grant.covers([x, z], 0, corner, 16));
                assert!(!old.covers([x, z], 0, corner, 16));
            }
        }
        assert!(!grant.covers([3, 4], 0, corner, 16));
        let mut bad = wire.clone();
        let n = bad.len();
        for value in [-1_i32, 2, 6, i32::MAX] {
            bad[n - 4..].copy_from_slice(&value.to_be_bytes());
            assert!(read(&bad).is_none());
        }
        assert!(read(&wire[..n - 1]).is_none());
        log.test_save((3, 3));
        assert!(!grant.still_valid(&log, &mut cursor));
        let mut next = grant;
        next.exclude_writes(&log, cursor).unwrap();
        assert!(!next.covers([4, 4], 0, corner, 16));
        assert_eq!(next, old);
    }

    #[test]
    fn maxless_overlap_guard_contains_every_changed_cell_and_its_full_sampling_halo() {
        for center in [(-8, 11), (0, 0), (19, -33)] {
            for dx in -5..=5 {
                for dz in -5..=5 {
                    let mut g = WindowOverlap {
                        from: 0,
                        to: 1,
                        shift: -16,
                        center,
                        exclude: -1,
                        diagonal: -1,
                    };
                    let log = FarChanges::default();
                    let (x, z) = (center.0 + dx, center.1 + dz);
                    log.test_save((x, z));
                    g.exclude_writes(&log, 0).unwrap();
                    for level in 0..=4 {
                        let at = [x >> level, z >> level];
                        for i in -1..=1 {
                            for j in -1..=1 {
                                assert!(!g.covers([at[0] + i, at[1] + j], level, [12., 93.], 128));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn maxless_overlap_needs_a_current_continuous_placement_once() {
        let inbox = super::super::Inbox::default();
        let base = BigInt::from(1) << 207usize;
        let up = &base + 128_i32;
        let grant = WindowOverlap {
            from: 22,
            to: 23,
            shift: 128,
            center: (0, 0),
            exclude: -1,
            diagonal: -1,
        };
        let bytes = grant.encode();
        inbox.placement(22, &base, false);
        assert!(inbox.overlap(&bytes).is_none());
        inbox.placement(23, &up, true);
        assert_eq!(inbox.overlap(&bytes), Some(grant));
        assert!(inbox.overlap(&bytes).is_none());
        inbox.placement(22, &base, false);
        inbox.placement(23, &up, false);
        assert!(inbox.overlap(&bytes).is_none());
        inbox.placement(22, &base, false);
        inbox.placement(23, &up, true);
        inbox.cancel();
        assert!(inbox.overlap(&bytes).is_none());
        assert!(withdrawn(&[0, WITHDRAW, 0, 0, 0, 23], 23));
        assert!(!withdrawn(&[0, WITHDRAW, 0, 0, 0, 22], 23));
        assert!(!withdrawn(&[0, WITHDRAW, 0, 0, 0, 23, 1], 23));
    }

    #[test]
    fn maxless_overlap_revocation_is_per_view_and_reopening_needs_fresh_confirmation() {
        use super::super::{Inbox, sections::access};

        let grant = WindowOverlap {
            from: 8,
            to: 9,
            shift: -16,
            center: (-1, 4),
            exclude: -1,
            diagonal: -1,
        };
        let bytes = grant.encode();
        let base = -(BigInt::from(1) << 207usize);
        let first = Inbox::default();
        let second = Inbox::default();
        for inbox in [&first, &second] {
            inbox.placement(8, &base, false);
            inbox.placement(9, &(&base - 16_i32), true);
        }
        assert_eq!(first.section_access(&access(8, false)), None);
        assert!(!first.section_blocked());
        assert_eq!(first.section_access(&access(9, false)), Some(false));
        assert!(first.section_blocked());
        assert!(first.overlap(&bytes).is_none());
        assert_eq!(first.section_access(&access(9, true)), Some(true));
        assert!(!first.section_blocked());
        assert!(first.overlap(&bytes).is_none());
        assert_eq!(second.overlap(&bytes), Some(grant));

        first.placement(10, &base, true);
        let returned = WindowOverlap {
            from: 9,
            to: 10,
            shift: 16,
            ..grant
        };
        let mut lease = Lease {
            grant: returned,
            since: 0,
            until: std::time::Instant::now() + std::time::Duration::from_secs(6),
        };
        let revoke = lease.withdraw(None).unwrap();
        assert!(!second.withdraw_overlap(&revoke));
        assert!(first.withdraw_overlap(&revoke));
        assert!(first.overlap(&returned.encode()).is_none());
    }

    #[test]
    fn maxless_overlap_excludes_edits_boundary_faces_and_points_beyond_the_offer() {
        let mut grant = WindowOverlap {
            from: 10,
            to: 11,
            shift: 128,
            center: (0, 0),
            exclude: 2,
            diagonal: 4,
        };
        let test = |g: &WindowOverlap, x, y| g.covers([x, 0], 0, y, 16);
        for x in [-15, -4, 4, 15] {
            assert!(test(&grant, x, [-63., 447.]));
        }
        for x in [-17, -3, 0, 3, 16] {
            assert!(!test(&grant, x, [0., 120.]));
        }
        assert!(!test(&grant, 5, [-64., 120.]));
        assert!(!test(&grant, 5, [-63., 448.]));
        assert!(!test(&grant, 5, [0., f32::NAN]));
        grant.shift = -128;
        assert!(test(&grant, 5, [-191., 319.]));
        assert!(!test(&grant, 5, [-191., 320.]));
        assert!(!grant.covers([i32::MAX, 0], 10, [1., 2.], MAX_DISTANCE));
        let mut wire = grant.encode();
        assert_eq!(WindowOverlap::decode(&wire, 11, (10, -128)), Some(grant));
        assert!(WindowOverlap::decode(&wire, 12, (10, -128)).is_none());
        assert!(WindowOverlap::decode(&wire, 11, (8, -128)).is_none());
        assert!(WindowOverlap::decode(&wire, 11, (10, 128)).is_none());
        wire.push(0);
        assert!(WindowOverlap::decode(&wire, 11, (10, -128)).is_none());
    }
}
