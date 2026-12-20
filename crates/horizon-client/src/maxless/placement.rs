//! Assign disjoint vertical windows to players sorted by absolute block Y.
//! For each of the section-aligned choices, a legal predecessor has the same
//! origin or belongs to a suffix of the previous row. Suffix minima make
//! both passes linear in the number of choices after sorting. No computation
//! is proportional to the distance between players.
use super::{BigInt, SHAPE, SLAB_HEIGHT, SLABS};
use std::cmp::Reverse;

// The 192-block preferred interior leaves 224 blocks at either end. Going
// beyond this cap for one player would lose hysteresis at the middle band.
const TARGET: i32 = (SHAPE.height - 192) / 2;
const SAFETY: i32 = 64;

/// Among forty regular tilings, a demand of 8r blocks of clearance
/// forbids at most r phases per player. The tests supply matching upper
/// bounds, even when tilings with gaps are allowed.
fn guaranteed_margin(players: usize) -> i32 {
    (SLAB_HEIGHT / 2) * ((SLABS - 1) / players.max(1)) as i32
}

#[derive(Clone, Copy, Default, Debug, Eq, Ord, PartialOrd, PartialEq)]
struct Cost {
    near_edge: u64,
    windows: usize,
    outside_preferred: usize,
    changes: usize,
    distance: u64,
}

fn depth(local: i32) -> i32 {
    (local - SHAPE.min_y).min(SHAPE.min_y + SHAPE.height - 1 - local)
}

impl Cost {
    fn add(mut self, local: i32, moved: bool, new: bool) -> Self {
        let depth = depth(local);
        self.near_edge += (SAFETY - depth).max(0).pow(2) as u64;
        self.windows += usize::from(new);
        self.outside_preferred += usize::from(depth < TARGET);
        self.changes += usize::from(moved);
        self.distance += (2 * local - (2 * SHAPE.min_y + SHAPE.height - 1)).unsigned_abs() as u64;
        self
    }
}

struct Player {
    index: usize,
    /// Largest possible origin. Choice k subtracts k strides from it.
    top: BigInt,
    choices: Choices,
}

/// A row of the planner after removing the absolute altitude.
struct Choices {
    first: i32,
    admitted: [bool; SLABS],
    gap: usize,
    preferred: Option<i32>,
}

impl Choices {
    fn costs(&self, prev: Option<&Paths<Cost>>, minimum: i32) -> Paths<Cost> {
        advance(prev, self.gap, Cost::default(), |cost, k, new| {
            let offset = k as i32 * SLAB_HEIGHT;
            let local = self.first + offset;
            (self.admitted[k] && depth(local) >= minimum)
                .then(|| cost.add(local, self.preferred != Some(offset), new))
        })
    }
}

fn winner(path: &Paths<Cost>) -> Option<usize> {
    path.iter()
        .enumerate()
        .filter_map(|(k, entry)| Some((entry.as_ref()?.0, k)))
        .min()
        .map(|(_, k)| k)
}

type Paths<T> = [Option<(T, usize)>; SLABS];

fn advance<T: Ord + Copy>(
    prev: Option<&Paths<T>>,
    gap: usize,
    initial: T,
    add: impl Fn(T, usize, bool) -> Option<T>,
) -> Paths<T> {
    let Some(prev) = prev else {
        return std::array::from_fn(|k| add(initial, k, true).map(|cost| (cost, 0)));
    };
    let mut suffix = [None; SLABS];
    let mut best: Option<(T, usize)> = None;
    for j in (0..SLABS).rev() {
        if let Some((cost, _)) = prev[j] {
            best = Some(best.map_or((cost, j), |prior| prior.min((cost, j))));
        }
        suffix[j] = best;
    }
    std::array::from_fn(|k| {
        // The origin difference in strides is gap + j - k. For a new
        // window it must be at least SLABS. All other overlaps are illegal.
        let same = k.checked_sub(gap).and_then(|j| {
            let (cost, _) = prev[j]?;
            Some((add(cost, k, false)?, j))
        });
        let first = (SLABS + k).saturating_sub(gap);
        let new = suffix
            .get(first)
            .copied()
            .flatten()
            .and_then(|(cost, j)| Some((add(cost, k, true)?, j)));
        same.into_iter().chain(new).min()
    })
}

// A group can already occupy the best windows while at least one player
// is outside the solo band. Recomputing absolute positions there can copy
// several MiB per player on every tick. For live, disjoint writers, the
// first pass needs only local residues and gaps between consecutive rows.
fn margin_row(
    prior: Option<&Paths<Reverse<i32>>>,
    gap: usize,
    first: i32,
    admitted: &[bool; SLABS],
) -> Paths<Reverse<i32>> {
    advance(prior, gap, Reverse(TARGET), |Reverse(margin), k, _| {
        let local = first + k as i32 * SLAB_HEIGHT;
        admitted[k].then(|| Reverse(margin.min(depth(local))))
    })
}

fn can_keep(best: i32, count: usize, actual: i32) -> bool {
    let keep = (best - SLAB_HEIGHT)
        .max(SAFETY)
        .max(guaranteed_margin(count));
    count > 1 && (SAFETY..TARGET).contains(&best) && actual >= keep
}

/// Distance between ordered origins, saturated once every pair of local
/// choices is disjoint. No temporary large integer, even across a carry.
pub(crate) fn writer_gap(lower: &BigInt, upper: &BigInt) -> i32 {
    const LIMIT: i32 = 3 * SHAPE.height;
    let low = super::compact::low16;
    let delta = i32::from(low(upper).wrapping_sub(low(lower)));
    if delta >= LIMIT {
        return LIMIT;
    }
    if lower.sign() != upper.sign() {
        // Crossing zero makes the distance at least either magnitude.
        return i32::try_from(upper)
            .unwrap_or(LIMIT)
            .saturating_sub(i32::try_from(lower).unwrap_or(-LIMIT))
            .min(LIMIT);
    }
    // Any exact gap below LIMIT must be the residue above. Verify that
    // |small| + delta == |large|, propagating a carry only as far as
    // needed. All remaining words, including the length, must match.
    let (small, large) = if lower.sign() == num_bigint::Sign::Minus {
        (upper, lower)
    } else {
        (lower, upper)
    };
    let mut a = small.iter_u64_digits();
    let mut b = large.iter_u64_digits();
    let mut carry = delta as u64;
    while carry != 0 {
        let (word, next) = a.next().unwrap_or_default().overflowing_add(carry);
        if b.next() != Some(word) {
            return LIMIT;
        }
        carry = u64::from(next);
    }
    if a.eq(b) { delta } else { LIMIT }
}

/// A sufficient test for retaining an already valid, fully occupied
/// layout. The caller excludes commands, unplaced guests, corrections and
/// pending vehicle transfers. No result survives this tick.
pub fn balanced_live(positions: &mut [(&BigInt, i32)], writers: usize) -> bool {
    let n = positions.len();
    if n < 2 || n < writers {
        return false;
    }
    let mut actual = TARGET;
    for &(_, y) in positions.iter() {
        if !(SHAPE.min_y..SHAPE.min_y + SHAPE.height).contains(&y) {
            return false;
        }
        actual = actual.min(depth(y));
    }
    if actual == TARGET {
        return false;
    }
    // With little clearance, hysteresis is disabled. We can still accept
    // the exact winning path, including its choice among tied layouts.
    let tight = actual < SAFETY.max(guaranteed_margin(n));
    let mut verify = Vec::new();
    // Within one writer the same origin reference occurs many times.
    // Local Y orders its occupants. Disjoint writers cannot interleave.
    let same = |a: &BigInt, b: &BigInt| std::ptr::eq(a, b) || a == b;
    positions.sort_unstable_by(|&(a, y), &(b, z)| {
        if std::ptr::eq(a, b) {
            y.cmp(&z)
        } else {
            a.cmp(b).then(y.cmp(&z))
        }
    });
    let mut prior = None;
    let mut used = 0;
    let mut rows = None;
    let mut bounds = None;
    for &(origin, y) in positions.iter() {
        let offset = (y - SHAPE.min_y).div_euclid(SLAB_HEIGHT);
        let first = y - offset * SLAB_HEIGHT;
        let gap = if let Some((prev, last)) = prior {
            let distance = if same(origin, prev) {
                0
            } else {
                used += 1;
                // Above three heights, even after either local offset,
                // all pairs of candidate origins are disjoint.
                let delta = writer_gap(prev, origin);
                if delta < SHAPE.height {
                    return false;
                }
                bounds = shift_limits(origin);
                delta / SLAB_HEIGHT
            };
            (distance + offset - last) as usize
        } else {
            used = 1;
            bounds = shift_limits(origin);
            0
        };
        prior = Some((origin, offset));
        // Candidate k moves this writer by (offset - k) sections.
        let admitted = match bounds {
            Some((min, max)) => {
                std::array::from_fn(|k| (min..=max).contains(&((offset - k as i32) * SLAB_HEIGHT)))
            }
            None => [true; SLABS],
        };
        rows = Some(margin_row(rows.as_ref(), gap, first, &admitted));
        if tight {
            let shift = preferred_shift(y, bounds);
            let choices = Choices {
                gap,
                first,
                admitted,
                preferred: Some(offset * SLAB_HEIGHT - shift),
            };
            verify.push((choices, offset as usize));
        }
    }
    let Some((Reverse(best), _)) = rows.and_then(|row| row.into_iter().flatten().min()) else {
        return false;
    };
    if used != writers {
        return false;
    }
    if !tight {
        return can_keep(best, n, actual);
    }
    if actual != best {
        return false;
    }
    // Every link in the current path has to be the same one that
    // backtracking would follow. No table of absolute origins is needed.
    let mut previous = 0;
    let mut path = None;
    for (choices, current) in verify {
        let next = choices.costs(path.as_ref(), best);
        if next[current].is_none_or(|(_, parent)| parent != previous) {
            return false;
        }
        previous = current;
        path = Some(next);
    }
    path.as_ref().and_then(winner) == Some(previous)
}

// The input writers are already writable. Only shifts within a window
// matter, so both distances can saturate without losing an edge case.
fn shift_limits(origin: &BigInt) -> Option<(i32, i32)> {
    let (low, high) = super::storage_edges(origin)?;
    let min = -writer_gap(low, origin);
    let max = writer_gap(origin, high);
    (min > -SHAPE.height || max < SHAPE.height).then_some((min, max))
}

// Window::recenter for a resident, unclamped foot block. Negative
// differences use floor division just like an arithmetic right shift.
fn preferred_shift(y: i32, bounds: Option<(i32, i32)>) -> i32 {
    use super::STRIDE;
    if depth(y) >= TARGET {
        return 0;
    }
    let shift = (y - STRIDE / 2).div_euclid(STRIDE) * STRIDE;
    bounds.map_or(shift, |(min, max)| shift.clamp(min, max))
}

pub struct Plan {
    pub origins: Vec<BigInt>,
    /// Foot blocks in their chosen windows, in the input order.
    pub local: Vec<i32>,
    minimum: i32,
}

impl Plan {
    /// Only for live owners that still cover the entire group. Small changes in
    /// vertical separation can swap a shared writer with two disjoint writers
    /// every tick. Retain the current assignment within one section of optimum,
    /// preserving the safety margin and never delaying a normal solo step.
    pub fn can_stay(&self, local: impl ExactSizeIterator<Item = i32>) -> bool {
        local.len() == self.origins.len()
            && can_keep(
                self.minimum,
                self.origins.len(),
                local.map(depth).min().unwrap_or(0),
            )
    }
}

/// One placed player in a writable window, without commands or reserved
/// writers. The preferred shift centers the player and incurs no change
/// cost. If an encoding edge prevents centering, clipping gives the unique
/// greatest margin. Either way the full solver chooses this same window.
pub(super) fn solo_step(origin: &BigInt, y: i32) -> Plan {
    let shift = preferred_shift(y, shift_limits(origin));
    let local = y - shift;
    Plan {
        origins: vec![origin + shift],
        local: vec![local],
        minimum: depth(local).min(TARGET),
    }
}

/// Each input is (absolute block Y, preferred origin). The first pass
/// maximizes the minimum available headroom up to TARGET. With that bound
/// fixed, every remaining cost is additive, so the second pass can find the
/// cheapest complete assignment without sacrificing anyone's minimum.
pub fn arrange(positions: &[(BigInt, BigInt)]) -> Plan {
    search(positions, false, positions.len()).expect("a tiling covers the integer line")
}

/// A server can place players only in windows it can save. Restrict both
/// passes before ranking candidates, so a non-writable but otherwise better
/// choice cannot take precedence over the current legal placement.
pub fn arrange_writable(positions: &[(BigInt, BigInt)]) -> Option<Plan> {
    search(positions, true, positions.len())
}

/// Entries at and after `fixed` name midpoints of windows holding a vehicle
/// for another dimension. Their preferred origin is mandatory for both
/// passes. With two such windows a small intervening gap can be infeasible
/// until a pending arrival releases its source.
pub fn arrange_with_reservations(positions: &[(BigInt, BigInt)], fixed: usize) -> Option<Plan> {
    search(positions, true, fixed)
}

fn search(positions: &[(BigInt, BigInt)], writable: bool, fixed: usize) -> Option<Plan> {
    if positions.is_empty() {
        return Some(Plan {
            origins: Vec::new(),
            local: Vec::new(),
            minimum: 0,
        });
    }
    let mut order: Vec<_> = (0..positions.len()).collect();
    order.sort_unstable_by(|&a, &b| positions[a].0.cmp(&positions[b].0).then(a.cmp(&b)));
    let mut players: Vec<Player> = Vec::with_capacity(order.len());
    let mut margins = None;
    let bits = SLAB_HEIGHT.trailing_zeros() as usize;
    for index in order {
        let (y, preference) = &positions[index];
        let residue = i32::from(super::compact::low16(y)) - SHAPE.min_y;
        let first = SHAPE.min_y + residue.rem_euclid(SLAB_HEIGHT);
        let top = y - first;
        // Any larger gap already permits every pair of choices.
        let gap = players.last().map_or(0, |prev| {
            usize::try_from((&top - &prev.top) >> bits).unwrap_or(2 * SLABS)
        });
        let preferred = i32::try_from(&top - preference).ok();
        let mut admitted = if writable && let Some((low, high)) = super::storage_edges(&top) {
            // Invert low <= top - offset <= high once. Saturating a
            // difference outside i32 cannot change the membership of
            // any local offset, and avoids forty large temporaries.
            let shift = |end: &BigInt| {
                i32::try_from(&top - end)
                    .unwrap_or_else(|_| if top < *end { i32::MIN } else { i32::MAX })
            };
            let allowed = shift(high)..=shift(low);
            std::array::from_fn(|k| allowed.contains(&(k as i32 * SLAB_HEIGHT)))
        } else {
            [true; SLABS]
        };
        if index >= fixed {
            for (k, slot) in admitted.iter_mut().enumerate() {
                *slot &= preferred == Some(k as i32 * SLAB_HEIGHT);
            }
        }
        let choices = Choices {
            admitted,
            first,
            gap,
            preferred,
        };
        margins = Some(margin_row(margins.as_ref(), gap, first, &choices.admitted));
        players.push(Player {
            index,
            top,
            choices,
        });
    }
    let (Reverse(minimum), _) = margins?.into_iter().flatten().min()?;
    let mut path = None;
    let mut predecessors: Vec<[u8; SLABS]> = Vec::with_capacity(players.len());
    for player in &players {
        let next = player.choices.costs(path.as_ref(), minimum);
        predecessors.push(next.map(|entry| entry.map_or(0, |(_, j)| j as u8)));
        path = Some(next);
    }
    let mut k = winner(&path?).expect("first pass has a witness");
    let mut answer = vec![BigInt::default(); players.len()];
    let mut local = vec![0; players.len()];
    for (player, row) in players.into_iter().zip(predecessors).rev() {
        let offset = k as i32 * SLAB_HEIGHT;
        local[player.index] = player.choices.first + offset;
        answer[player.index] = player.top - offset;
        k = usize::from(row[k]);
    }
    Some(Plan {
        origins: answer,
        local,
        minimum,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(heights: &[i32], offset: &BigInt) -> Vec<BigInt> {
        let points: Vec<_> = heights
            .iter()
            .map(|&y| (offset + y, offset.clone()))
            .collect();
        let plan = arrange(&points);
        let origins = plan.origins;
        for (((height, _), origin), local) in points.iter().zip(&origins).zip(plan.local) {
            assert_eq!(&(origin + local), height);
            assert_eq!(origin % SLAB_HEIGHT, BigInt::default());
            let local = i32::try_from(height - origin).unwrap();
            assert!((-192..448).contains(&local));
            let guaranteed = guaranteed_margin(heights.len()).min(TARGET);
            assert!((local + 192).min(447 - local) >= guaranteed);
            for other in &origins {
                if other > origin {
                    assert!(other - origin >= BigInt::from(640));
                }
            }
        }
        origins
    }

    #[test]
    fn maxless_portal_reservations_share_disjoint_windows_and_release_a_gap() {
        for base in [BigInt::ZERO, -(BigInt::from(1u8) << 8192usize)] {
            let at = |y: i32, p: i32| (&base + y, &base + p);
            // [−192,447] and [608,1247] leave a gap of just ten sections.
            let left = at(128, 0);
            let right = at(928, 800);
            let visitors = [at(447, 320), at(608, 480), left.clone(), right.clone()];
            let plan = arrange_with_reservations(&visitors, 2).unwrap();
            assert_eq!(
                plan.origins,
                [base.clone(), &base + 800i32, base.clone(), &base + 800i32]
            );
            let gap = [at(492, 352), left, right];
            assert!(arrange_with_reservations(&gap, 1).is_none());
            let freed = arrange_with_reservations(&gap[..2], 1).unwrap();
            assert_eq!(freed.origins[1], base);
            assert!(freed.origins[0] >= &base + 640i32);
        }
    }

    #[test]
    fn maxless_distance_checks_every_high_word_at_a_carry_and_its_low_word_alias() {
        for k in [16usize, 63, 64, 127, 128, 129, 32511] {
            let p = BigInt::from(1u8) << k;
            for origin in [BigInt::ZERO, p.clone(), -p] {
                let lower = &origin - 240;
                for gap in [0, 16, 640, 656, 1919, 1920, 65536, 66176, i32::MAX] {
                    assert_eq!(writer_gap(&lower, &(&lower + gap)), gap.min(1920));
                }
            }
        }
        let far = BigInt::from(1u8) << 150_000usize;
        assert_eq!(writer_gap(&(-&far), &far), 1920);
    }

    #[test]
    fn maxless_local_margins_agree_with_complete_placements() {
        let narrow = BigInt::ZERO;
        let wide = -(BigInt::from(1u8) << 27_401usize);
        for base in [&narrow, &wide] {
            for offsets in [[0, 0], [0, 640], [0, 656], [0, 16_384]] {
                let origins = offsets.map(|d: i32| base + d);
                let writers = if offsets[0] == offsets[1] { 1 } else { 2 };
                for y in [-130, -16, -1, 0, 15, 31, 32, 64] {
                    for z in [272, 255, 240, 224, 208, 339, 402] {
                        let mut locations = [(&origins[1], y), (&origins[0], z)];
                        let inputs = locations.map(|(o, p)| (o + p, o.clone()));
                        let full = arrange_writable(&inputs).unwrap();
                        assert_eq!(
                            balanced_live(&mut locations, writers),
                            full.can_stay([y, z].into_iter()),
                            "{offsets:?} with {y} and {z}"
                        );
                    }
                }
            }
        }
        let lo = BigInt::ZERO;
        let hi = BigInt::from(640);
        // The occupied frames should share a writer after approaching
        // further. An empty writer must always be handled by the full plan.
        assert!(balanced_live(&mut [(&hi, -16), (&lo, 272)], 2));
        assert!(!balanced_live(&mut [(&hi, -54), (&lo, 310)], 2));
        assert!(!balanced_live(&mut [(&lo, -16), (&lo, 272)], 2));
        assert!(!balanced_live(&mut [(&lo, 200), (&lo, 448)], 1));
        let distant = BigInt::from(1u8) << 27_401usize;
        assert!(balanced_live(
            &mut [(&distant, 112), (&hi, -16), (&lo, 272)],
            3
        ));
    }

    #[test]
    fn two_players_always_have_a_guard_even_after_negative_carries() {
        for y in -16..0 {
            for dy in 0..=898 {
                check(&[y + dy, y], &BigInt::default());
            }
        }
    }

    /// Independent exhaustive oracle. Generate complete covers, including
    /// disjoint windows with different phases, instead of keeping prefixes.
    fn enumerate(y: &[i32], mut visit: impl FnMut(&[i32])) {
        assert!(y.is_sorted());
        fn extend(y: &[i32], cover: &mut Vec<i32>, visit: &mut impl FnMut(&[i32])) {
            let Some((&feet, rest)) = y.split_first() else {
                visit(cover);
                return;
            };
            // Try all forty section-aligned owners. Prune only covers
            // that already overlap or go backwards.
            for origin in (feet - 447..=feet + 192).filter(|o| o % 16 == 0) {
                if cover
                    .last()
                    .is_some_and(|&prev| origin != prev && origin - prev < 640)
                {
                    continue;
                }
                cover.push(origin);
                extend(rest, cover, visit);
                cover.pop();
            }
        }
        extend(y, &mut Vec::new(), &mut visit);
    }

    #[test]
    fn best_possible_uniform_margins_for_one_to_forty_players() {
        for n in 1..=40 {
            let m = 8 * (39 / n) as i32;
            let mut points: Vec<_> = (0..640)
                .step_by((2 * m + 16) as usize)
                .map(|b| b + m)
                .collect();
            assert!(points.len() <= n);
            points.resize(n, *points.last().unwrap());
            // The points lie within one window's width. Any disjoint
            // cover uses at most two windows. Closing the gap can only
            // improve its minimum, so regular tilings are sufficient.
            let optimum = (0..640)
                .step_by(16)
                .map(|phase| {
                    points
                        .iter()
                        .map(|y| {
                            let d = (y - phase).rem_euclid(640);
                            d.min(639 - d)
                        })
                        .min()
                        .unwrap()
                })
                .max()
                .unwrap();
            assert_eq!(optimum, m, "{n} players");
            assert_eq!(guaranteed_margin(n), optimum);
            if n <= 6 {
                let mut best = i32::MIN;
                enumerate(&points, |cover| {
                    let margin = points
                        .iter()
                        .zip(cover)
                        .map(|(y, o)| (y - o + 192).min(o + 447 - y))
                        .min()
                        .unwrap();
                    best = best.max(margin);
                });
                assert_eq!(best, m);
            }
            let origins = check(&points, &BigInt::default());
            assert!(
                points
                    .iter()
                    .zip(origins)
                    .all(|(y, o)| depth(*y - i32::try_from(o).unwrap()) >= m.min(TARGET))
            );
        }
        // The previous five-slab layout forced the first player to
        // stand on an unloaded block, falling straight through a floor.
        let sites = [-192, -64, 64, 192, 320];
        let result = arrange(&sites.map(|y| (y.into(), 0.into())));
        assert_eq!(result.minimum, 63);
    }

    #[test]
    fn recurrence_matches_complete_cover_search() {
        for seed in 0..32i32 {
            let mut heights: Vec<_> = (0..6)
                .map(|i| ((i + 5) * (seed * 73 + 17) + i * i * 191).rem_euclid(1501) - 750)
                .collect();
            heights.sort_unstable();
            let points: Vec<_> = heights
                .iter()
                .map(|&y| {
                    (
                        BigInt::from(y),
                        BigInt::from((y - 64).div_euclid(128) * 128),
                    )
                })
                .collect();
            let evaluate = |cover: &[i32]| {
                let mut cost = Cost::default();
                for (i, &origin) in cover.iter().enumerate() {
                    cost = cost.add(
                        heights[i] - origin,
                        points[i].1 != BigInt::from(origin),
                        i == 0 || cover[i - 1] != origin,
                    );
                }
                let margin = heights
                    .iter()
                    .zip(cover)
                    .map(|(h, origin)| {
                        let y = h - origin;
                        (y + 192).min(447 - y)
                    })
                    .min()
                    .unwrap();
                (Reverse(margin.min(224)), cost)
            };
            let mut best: Option<(Reverse<i32>, Cost)> = None;
            enumerate(&heights, |cover| {
                let score = evaluate(cover);
                best = Some(best.map_or(score, |current| current.min(score)));
            });
            let found: Vec<_> = arrange(&points)
                .origins
                .into_iter()
                .map(|v| i32::try_from(v).unwrap())
                .collect();
            assert_eq!(Some(evaluate(&found)), best, "{heights:?}");
        }
    }

    #[test]
    fn reversing_across_a_shared_split_tie_retains_both_valid_incumbents() {
        // At 400 a shared writer wins on count. At 401 the disjoint
        // writers win on clearance. A short reversal must keep menus open.
        let plan = |y: i32| arrange(&[(80.into(), 112.into()), (y.into(), 112.into())]);
        assert_eq!(plan(400).origins, [112, 112].map(BigInt::from));
        assert_eq!(plan(401).origins, [-208, 432].map(BigInt::from));
        for y in 397..=403 {
            assert!(plan(y).can_stay([80 - 112, y - 112].into_iter()));
            assert!(plan(y).can_stay([80 + 208, y - 432].into_iter()));
        }
        assert!(!plan(430).can_stay([80 - 112, 430 - 112].into_iter()));
        assert!(!plan(370).can_stay([80 + 208, 370 - 432].into_iter()));
        // Safety comes first. A preferred move and a tightly packed
        // four-person tower cannot lose any of their guaranteed margin.
        let near = arrange(&[(210.into(), 0.into()), (224.into(), 0.into())]);
        assert!(!near.can_stay([210, 224].into_iter()));
        let tower = arrange(&[-192, -128, 0, 256].map(|y| (y.into(), 0.into())));
        assert!(!tower.can_stay([-192, -128, 0, 256].into_iter()));
    }

    #[test]
    fn dense_towers_remain_covered_and_exclusive_in_any_order() {
        for offset in [
            BigInt::default(),
            BigInt::from(1) << 207,
            BigInt::from(-1) << 207,
        ] {
            check(&[32, 160, 288], &offset);
            check(&[224, -64, 319, 320, 704, 96, 448, 447, -65, 96], &offset);
            let tower: Vec<_> = (-512..512).rev().collect();
            check(&tower, &offset);
            assert_eq!(check(&[32, 210, 191], &offset), vec![offset; 3]);
        }
    }

    #[test]
    fn no_dependence_on_intervening_slabs_or_floating_point() {
        let high = BigInt::from(1) << 32768usize;
        let positions = vec![(&high + 127i32, high.clone()), (-&high + 128i32, -&high)];
        assert_eq!(arrange(&positions).origins, vec![high.clone(), -high]);
    }
}
