//! Plan a set of nonoverlapping native windows for vertically separated players.
//! A block belongs to three possible windows (each has three aligned slabs).
//! Sort the players by absolute Y. Successive windows must either coincide or
//! be at least three strides apart. Therefore the minimum-cost prefix ending
//! at one of those three choices is sufficient for the entire suffix.
//!
//! The search costs O(n log n) comparisons to sort followed by at most 9n
//! transitions. A cover always exists, e.g. the aligned tiling with consecutive
//! origins 384 blocks apart. No state depends on the distance between players.
use super::{BigInt, STRIDE};

const HEIGHT: i32 = STRIDE * 3;

#[derive(Clone, Copy, Default, Debug, Eq, Ord, PartialOrd, PartialEq)]
struct Cost {
    // Keep players away from a physical edge, especially their head and feet.
    near_edge: u64,
    windows: usize,
    outside_preferred: usize,
    changes: usize,
    distance: u64,
}

impl Cost {
    fn add(mut self, local: i32, moved: bool, new: bool) -> Self {
        let depth = (local + 64).min(319 - local);
        self.near_edge += (32 - depth).max(0).pow(2) as u64;
        self.windows += usize::from(new);
        self.outside_preferred += usize::from(depth < 96);
        self.changes += usize::from(moved);
        self.distance += (2 * local - 255).unsigned_abs() as u64;
        self
    }
}

struct Choice {
    origin: BigInt,
    path: Option<(Cost, usize)>,
}

/// Each input is (absolute block Y, preferred origin). Return one origin
/// per input in the same order. Only call on a join, travel or an edge.
pub fn arrange(positions: &[(BigInt, BigInt)]) -> Vec<BigInt> {
    if positions.is_empty() {
        return vec![];
    }
    let mut order: Vec<_> = (0..positions.len()).collect();
    order.sort_unstable_by(|&a, &b| positions[a].0.cmp(&positions[b].0).then(a.cmp(&b)));
    let mut rows: Vec<[Choice; 3]> = Vec::with_capacity(order.len());
    for &index in &order {
        let (y, preference) = &positions[index];
        let top: BigInt = ((y + 64i32) >> 7usize) << 7usize;
        let previous = rows.last();
        let row = std::array::from_fn(|k| {
            let origin = &top - k as i32 * STRIDE;
            let local = i32::try_from(y - &origin).expect("one of the three containing windows");
            let moved = &origin != preference;
            let path = match previous {
                None => Some((Cost::default().add(local, moved, true), 0)),
                Some(choices) => choices
                    .iter()
                    .enumerate()
                    .filter_map(|(j, prior)| {
                        let (cost, _) = prior.path?;
                        let new = prior.origin != origin;
                        if new && &origin - &prior.origin < BigInt::from(HEIGHT) {
                            return None;
                        }
                        Some((cost.add(local, moved, new), j))
                    })
                    .min(),
            };
            Choice { origin, path }
        });
        rows.push(row);
    }
    let (_, mut k) = rows
        .last()
        .unwrap()
        .iter()
        .enumerate()
        .filter_map(|(j, node)| Some((node.path?.0, j)))
        .min()
        .expect("the aligned tiling covers every altitude");
    let mut answer = vec![BigInt::default(); order.len()];
    for (index, row) in order.into_iter().zip(rows).rev() {
        let chosen = &row[k];
        answer[index].clone_from(&chosen.origin);
        k = chosen.path.unwrap().1;
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(heights: &[i32], offset: &BigInt) -> Vec<BigInt> {
        let points: Vec<_> = heights
            .iter()
            .map(|&y| (offset + y, offset.clone()))
            .collect();
        let origins = arrange(&points);
        for ((height, _), origin) in points.iter().zip(&origins) {
            assert_eq!(origin % STRIDE, BigInt::default());
            let local = i32::try_from(height - origin).unwrap();
            assert!((-64..320).contains(&local));
            if heights.len() <= 2 {
                assert!((-32..288).contains(&local));
            }
            for other in &origins {
                if other > origin {
                    assert!(other - origin >= HEIGHT.into());
                }
            }
        }
        origins
    }

    #[test]
    fn two_players_always_have_a_guard_even_after_negative_carries() {
        for y in -128..0 {
            for dy in 0..=514 {
                check(&[y + dy, y], &BigInt::default());
            }
        }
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
        assert_eq!(arrange(&positions), vec![high.clone(), -high]);
    }
}
