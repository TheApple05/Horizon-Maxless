//! A wet side must meet the saved or generated geometry in the next tile.
//! The adjacent store reads aligned whole grids. Retain nearby reads on the
//! worker that owns this immutable origin, so the next center can reuse them.
use super::{CELLS, Column, LodSampler, Piece, SectionMesh, coarser, mesh::EdgeColumn};
use crate::lod::{Span, Spans};
use std::{
    collections::VecDeque,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

const COUNT: usize = CELLS * CELLS;
// Fits the active wave of wet reads as a radius-32 coastal plan expands.
const CACHE_TILES: usize = 96;
const CACHE_BYTES: usize = 8 << 20;
type Grid = Rc<Vec<Column>>;

pub(super) struct Grids {
    tiles: VecDeque<(Piece, Grid, usize)>,
    bytes: usize,
    max_tiles: usize,
    max_bytes: usize,
}

#[cfg(test)]
impl Default for Grids {
    fn default() -> Self {
        Self::new(1)
    }
}

fn edge_cell(side: usize, row: usize) -> usize {
    match side {
        0 => row * CELLS,
        1 => row * CELLS + CELLS - 1,
        2 => row,
        3 => (CELLS - 1) * CELLS + row,
        _ => unreachable!(),
    }
}

fn neighbor(mut piece: Piece, side: usize) -> Option<Piece> {
    let (dx, dz) = [(-1, 0), (1, 0), (0, -1), (0, 1)][side];
    piece.key.x = piece.key.x.checked_add(dx)?;
    piece.key.z = piece.key.z.checked_add(dz)?;
    // The column sampler accepts signed block X/Z, including its last cell.
    piece.key.x.checked_mul(piece.key.size())?;
    piece.key.z.checked_mul(piece.key.size())?;
    Some(piece)
}

fn wet(spans: &[Span], liquids: &[bool]) -> bool {
    spans
        .iter()
        .any(|s| liquids.get(s.state.0 as usize) == Some(&true))
}

impl Grids {
    pub(super) fn new(workers: usize) -> Self {
        Self {
            tiles: VecDeque::new(),
            bytes: 0,
            max_tiles: CACHE_TILES / workers,
            max_bytes: CACHE_BYTES / workers,
        }
    }

    fn sample(
        &mut self,
        piece: Piece,
        sampler: &mut dyn LodSampler,
        quit: &AtomicBool,
    ) -> Option<Grid> {
        if quit.load(Ordering::Acquire) {
            return None;
        }
        if let Some(i) = self.tiles.iter().position(|(key, _, _)| *key == piece) {
            let entry = self.tiles.remove(i).unwrap();
            let grid = Rc::clone(&entry.1);
            self.tiles.push_back(entry);
            return Some(grid);
        }
        let [x, _, z] = piece.key.origin();
        let grid = sampler.grid(x, z, piece.key.size() / CELLS as i32, CELLS);
        (grid.len() == COUNT).then(|| Rc::new(grid))
    }

    // Called immediately after sampling, which moves a cache hit to the back.
    fn retain(&mut self, piece: Piece, grid: &Grid) {
        if self.tiles.back().is_some_and(|entry| entry.0 == piece) {
            return;
        }
        // The inline spans are part of Column. Charge spilled capacities,
        // including unused slots in buffers the sampler may have reserved.
        let bytes = std::mem::size_of::<Vec<Column>>()
            + 2 * std::mem::size_of::<usize>()
            + grid.capacity() * std::mem::size_of::<Column>()
            + grid
                .iter()
                .filter(|c| c.spans.0.spilled())
                .map(|c| c.spans.0.capacity() * std::mem::size_of::<Span>())
                .sum::<usize>();
        if bytes > self.max_bytes {
            return;
        }
        while self.tiles.len() >= self.max_tiles || self.bytes + bytes > self.max_bytes {
            self.bytes -= self.tiles.pop_front().unwrap().2;
        }
        self.bytes += bytes;
        self.tiles.push_back((piece, Rc::clone(grid), bytes));
    }

    fn edge(
        &mut self,
        piece: Piece,
        side: usize,
        sampler: &mut dyn LodSampler,
        quit: &AtomicBool,
    ) -> Option<Vec<Spans>> {
        let Some(next) = neighbor(piece, side) else {
            return Some(Vec::new());
        };
        let grid = self.sample(next, sampler, quit)?;
        self.retain(next, &grid);
        Some(
            (0..CELLS)
                .map(|row| grid[edge_cell(side ^ 1, row)].spans.clone())
                .collect(),
        )
    }

    pub(super) fn build(
        &mut self,
        piece: Piece,
        sampler: &mut dyn LodSampler,
        liquids: &[bool],
        quit: &AtomicBool,
        mut mesh: impl FnMut(&[Column], &[Vec<EdgeColumn<'_>>; 4]) -> Option<SectionMesh>,
    ) -> Option<SectionMesh> {
        let grid = self.sample(piece, sampler, quit)?;
        let original: &[Column; COUNT] = grid.as_slice().try_into().ok()?;
        if original.iter().all(|c| c.spans.is_empty()) {
            return Some(SectionMesh::default());
        }
        let mut sides: [Vec<Spans>; 4] = Default::default();
        let mut wet_sides = [false; 4];
        let mut rim_water = [false; COUNT];
        for (s, flag) in wet_sides.iter_mut().enumerate() {
            for row in 0..CELLS {
                let i = edge_cell(s, row);
                rim_water[i] = wet(&original[i].spans, liquids);
                *flag |= rim_water[i];
            }
        }
        if wet_sides.iter().any(|&s| s) {
            self.retain(piece, &grid);
        }
        for (side, columns) in sides.iter_mut().enumerate() {
            if wet_sides[side] {
                *columns = self.edge(piece, side, sampler, quit)?;
            }
        }
        let stride = piece.key.size() / CELLS as i32;
        let edges = edge_refs(&sides, &rim_water, stride);
        if quit.load(Ordering::Acquire) {
            return None;
        }
        if let Some(result) = mesh(original, &edges) {
            return Some(result);
        }
        // Preserve exact liquid contacts during interior reduction. A dry
        // border we haven't read might also face water in the next tile.
        let mut pinned = rim_water;
        for (side, other) in sides.iter().enumerate() {
            for row in 0..CELLS {
                pinned[edge_cell(side, row)] |=
                    !wet_sides[side] || other.get(row).is_some_and(|spans| wet(spans, liquids));
            }
        }
        if let Some(result) = reduce(original, &pinned, liquids, quit, |c| mesh(c, &edges)) {
            return Some(result);
        }
        // An unusually dense dry rim may itself exceed the mesh limit. Only
        // now inspect the other sides. Every cell touching liquid in either
        // tile stays exact. Dry cliffs can use the normal coarse reduction.
        if wet_sides.iter().all(|&wet| wet) {
            return None;
        }
        let mut contacts = rim_water;
        for (s, known) in sides.iter().enumerate() {
            let neighbor;
            let columns = if wet_sides[s] {
                known
            } else {
                neighbor = self.edge(piece, s, sampler, quit)?;
                &neighbor
            };
            for row in 0..CELLS {
                let i = edge_cell(s, row);
                contacts[i] |= columns.get(row).is_some_and(|spans| wet(spans, liquids));
            }
        }
        if contacts == pinned {
            return None;
        }
        reduce(original, &contacts, liquids, quit, |c| mesh(c, &edges))
    }
}

fn edge_refs<'a>(
    sides: &'a [Vec<Spans>; 4],
    rim_water: &[bool; COUNT],
    stride: i32,
) -> [Vec<EdgeColumn<'a>>; 4] {
    std::array::from_fn(|side| {
        let mut edges: Vec<EdgeColumn<'_>> = Vec::with_capacity(sides[side].len());
        for (row, col) in sides[side].iter().enumerate() {
            // Other cells on this side retain their original open faces.
            let spans = if rim_water[edge_cell(side, row)] {
                col.as_slice()
            } else {
                &[]
            };
            let end = (row as i32 + 1) * stride;
            if let Some(last) = edges.last_mut()
                && last.spans == spans
            {
                last.end = end;
            } else {
                edges.push(EdgeColumn {
                    start: row as i32 * stride,
                    end,
                    spans,
                    unknown: false,
                });
            }
        }
        edges
    })
}

fn reduce(
    original: &[Column; COUNT],
    pinned: &[bool; COUNT],
    liquids: &[bool],
    quit: &AtomicBool,
    mut mesh: impl FnMut(&[Column]) -> Option<SectionMesh>,
) -> Option<SectionMesh> {
    for width in [2, 4, 8, 16] {
        if quit.load(Ordering::Acquire) {
            return None;
        }
        let mut coarse = coarser(original, width);
        for side in 0..4 {
            for row in 0..CELLS {
                let i = edge_cell(side, row);
                if pinned[i] || wet(&coarse[i].spans, liquids) {
                    coarse[i].clone_from(&original[i]);
                }
            }
        }
        if let Some(result) = mesh(&coarse) {
            return Some(result);
        }
    }
    None
}

#[cfg(test)]
mod tests;
