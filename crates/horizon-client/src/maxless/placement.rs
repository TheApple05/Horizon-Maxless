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
    first: i32,
    admitted: [bool; SLABS],
    gap: usize,
    preferred: Option<i32>,
}

impl Player {
    fn local(&self, k: usize) -> i32 {
        self.first + k as i32 * SLAB_HEIGHT
    }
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

pub struct Plan {
    pub origins: Vec<BigInt>,
    minimum: i32,
}

impl Plan {
    /// Only for live owners that still cover the entire group. Small changes in
    /// vertical separation can swap a shared writer with two disjoint writers
    /// every tick. Retain the current assignment within one section of optimum,
    /// preserving the safety margin and never delaying a normal solo step.
    pub fn can_stay(&self, mut local: impl ExactSizeIterator<Item = i32>) -> bool {
        let keep = (self.minimum - SLAB_HEIGHT)
            .max(SAFETY)
            .max(guaranteed_margin(self.origins.len()));
        self.origins.len() > 1
            && local.len() == self.origins.len()
            && (SAFETY..TARGET).contains(&self.minimum)
            && local.all(|y| depth(y) >= keep)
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
        let player = Player {
            admitted,
            index,
            top,
            first,
            gap,
            preferred,
        };
        margins = Some(advance(
            margins.as_ref(),
            gap,
            Reverse(TARGET),
            |Reverse(prior), k, _| {
                player.admitted[k].then(|| Reverse(prior.min(depth(player.local(k)))))
            },
        ));
        players.push(player);
    }
    let (Reverse(minimum), _) = margins?.into_iter().flatten().min()?;
    let mut path = None;
    let mut predecessors: Vec<[u8; SLABS]> = Vec::with_capacity(players.len());
    for player in &players {
        let next = advance(
            path.as_ref(),
            player.gap,
            Cost::default(),
            |cost, k, new| {
                let local = player.local(k);
                (player.admitted[k] && depth(local) >= minimum)
                    .then(|| cost.add(local, player.preferred != Some(k as i32 * SLAB_HEIGHT), new))
            },
        );
        predecessors.push(next.map(|entry| entry.map_or(0, |(_, j)| j as u8)));
        path = Some(next);
    }
    let (_, mut k) = path
        .unwrap()
        .iter()
        .enumerate()
        .filter_map(|(k, entry)| Some((entry.as_ref()?.0, k)))
        .min()
        .expect("first pass has a witness");
    let mut answer = vec![BigInt::default(); players.len()];
    for (player, row) in players.into_iter().zip(predecessors).rev() {
        answer[player.index] = player.top - k as i32 * SLAB_HEIGHT;
        k = usize::from(row[k]);
    }
    Some(Plan {
        origins: answer,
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
        let origins = arrange(&points).origins;
        for ((height, _), origin) in points.iter().zip(&origins) {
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
