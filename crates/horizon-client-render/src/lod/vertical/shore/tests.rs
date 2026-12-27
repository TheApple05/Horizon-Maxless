use super::*;
use crate::lod::{Surface, TileKey, mesh::vertical_water_fixture};
use horizon_world::registry::BlockStateId;

const LIQUID: [bool; 3] = [false, false, true];
const PIECE: Piece = Piece {
    key: TileKey {
        x: -2,
        z: 3,
        level: 2,
    },
    dy: -640,
};

fn col(spans: &[(i16, i16, u32)]) -> Column {
    Column {
        surface: None,
        spans: spans
            .iter()
            .map(|&(min, max, state)| Span {
                min,
                max,
                state: BlockStateId(state),
                biome: 0,
                light: 240,
            })
            .collect(),
    }
}

struct Sampler<F> {
    at: F,
    reads: Vec<(i32, i32)>,
}

impl<F> Sampler<F> {
    fn new(at: F) -> Self {
        Self {
            at,
            reads: Vec::new(),
        }
    }
}

impl<F: Fn(i32, i32) -> Column + Send> LodSampler for Sampler<F> {
    fn sample(&mut self, _: i32, _: i32) -> Option<Surface> {
        unreachable!()
    }

    fn grid(&mut self, x: i32, z: i32, stride: i32, side: usize) -> Vec<Column> {
        assert_eq!(side, CELLS);
        assert_eq!(
            (
                x.rem_euclid(stride * side as i32),
                z.rem_euclid(stride * side as i32)
            ),
            (0, 0)
        );
        self.reads.push((x, z));
        let at = &self.at;
        (0..side as i32)
            .flat_map(|iz| (0..side as i32).map(move |ix| at(x + ix * stride, z + iz * stride)))
            .collect()
    }
}

fn ocean() -> Column {
    col(&[(-8, 0, 1), (0, 8, 2)])
}

fn water_side(mesh: &SectionMesh, side: usize, row: usize, height: f32) -> bool {
    let half = (row as f32 + 0.5) * 4.0;
    let (axis, across) = if side < 2 { (0, 2) } else { (2, 0) };
    let plane = if side % 2 == 0 { 0. } else { 64. };
    mesh.translucent.chunks_exact(4).any(|q| {
        let lo = |axis| q.iter().map(|v| v.pos[axis]).fold(f32::INFINITY, f32::min);
        let hi = |axis| {
            q.iter()
                .map(|v| v.pos[axis])
                .fold(f32::NEG_INFINITY, f32::max)
        };
        q.iter().all(|v| v.pos[axis] == plane)
            && lo(across) < half
            && half < hi(across)
            && lo(1) < height
            && height < hi(1)
    })
}

#[test]
fn vertical_sea_joins_all_four_tiles_but_keeps_drops_and_edited_walls() {
    let [x, _, z] = PIECE.key.origin();
    let mut source = Sampler::new(|wx, wz| {
        let (dx, dz) = (wx - x, wz - z);
        match (dx, dz) {
            // West has a lower water level, east a carved opening with a
            // retained ledge, north a taller bank, south an excavated cell.
            (-4, 12) => col(&[(-8, 0, 1), (0, 5, 2)]),
            (64, 24) => col(&[(-8, 0, 1), (3, 5, 1)]),
            (36, -4) => col(&[(-8, 10, 1)]),
            (48, 64) => Column::default(),
            _ => ocean(),
        }
    });
    let mut grids = Grids::default();
    let mesh = grids
        .build(
            PIECE,
            &mut source,
            &LIQUID,
            &AtomicBool::new(false),
            |center, edges| Some(vertical_water_fixture(PIECE.key, center, edges)),
        )
        .unwrap();
    assert_eq!(
        source.reads,
        [(x, z), (x - 64, z), (x + 64, z), (x, z - 64), (x, z + 64)]
    );
    let without = vertical_water_fixture(PIECE.key, &vec![ocean(); COUNT], &Default::default());
    for side in 0..4 {
        assert!(water_side(&without, side, 8, 4.5));
        for row in 0..CELLS {
            for y in [1.5, 3.5, 6.5] {
                let exposed = match (side, row) {
                    (0, 3) => y > 5.0,
                    (1, 6) => !(3.0..5.0).contains(&y),
                    (3, 12) => true,
                    _ => false,
                };
                assert_eq!(
                    water_side(&mesh, side, row, y),
                    exposed,
                    "side {side}, row {row}, y {y}"
                );
            }
        }
    }
    assert!(
        mesh.translucent
            .chunks_exact(4)
            .any(|q| q.iter().all(|v| v.pos[1] > 7.0))
    );
}

#[test]
fn vertical_cache_reuses_grid_reads_and_keeps_bands_and_origins_separate() {
    let mut source = Sampler::new(|_, _| ocean());
    let mut grids = Grids::default();
    let quit = AtomicBool::new(false);
    let empty = |_: &[Column], _: &[Vec<EdgeColumn<'_>>; 4]| Some(SectionMesh::default());
    for x in -4..=3 {
        for z in 0..8 {
            let p = Piece {
                key: TileKey { x, z, ..PIECE.key },
                ..PIECE
            };
            grids.build(p, &mut source, &LIQUID, &quit, empty).unwrap();
        }
    }
    // 64 centers plus eight neighbors along each outer side. No rereads.
    assert_eq!(source.reads.len(), 96);
    let old = source.reads.len();
    let other = Piece { dy: 640, ..PIECE };
    grids
        .build(other, &mut source, &LIQUID, &quit, empty)
        .unwrap();
    assert_eq!(source.reads.len(), old + 5);
    Grids::default()
        .build(other, &mut source, &LIQUID, &quit, empty)
        .unwrap();
    assert_eq!(source.reads.len(), old + 10);
    let mut dry = Sampler::new(|_, _| col(&[(0, 8, 1)]));
    let mut dry_cache = Grids::default();
    dry_cache
        .build(PIECE, &mut dry, &LIQUID, &quit, empty)
        .unwrap();
    assert_eq!(dry.reads.len(), 1);
    assert_eq!(dry_cache.bytes, 0);
}

#[test]
fn vertical_sampling_stops_before_each_new_grid_and_retries_failed_neighbors() {
    struct Cancel<'a> {
        quit: &'a AtomicBool,
        reads: usize,
        fail: bool,
    }
    impl LodSampler for Cancel<'_> {
        fn sample(&mut self, _: i32, _: i32) -> Option<Surface> {
            unreachable!()
        }
        fn grid(&mut self, _: i32, _: i32, _: i32, _: usize) -> Vec<Column> {
            self.reads += 1;
            if self.fail && self.reads == 2 {
                return Vec::new();
            }
            if !self.fail {
                self.quit.store(true, Ordering::Release);
            }
            vec![ocean(); COUNT]
        }
    }
    let quit = AtomicBool::new(true);
    let mut source = Cancel {
        quit: &quit,
        reads: 0,
        fail: false,
    };
    let empty = |_: &[Column], _: &[Vec<EdgeColumn<'_>>; 4]| Some(SectionMesh::default());
    let mut cache = Grids::default();
    assert!(
        cache
            .build(PIECE, &mut source, &LIQUID, &quit, empty)
            .is_none()
    );
    assert_eq!(source.reads, 0);
    quit.store(false, Ordering::Release);
    assert!(
        cache
            .build(PIECE, &mut source, &LIQUID, &quit, empty)
            .is_none()
    );
    assert_eq!(source.reads, 1);
    quit.store(false, Ordering::Release);
    source.fail = true;
    assert!(
        cache
            .build(PIECE, &mut source, &LIQUID, &quit, empty)
            .is_none()
    );
    assert_eq!(source.reads, 2);
    assert!(
        cache
            .build(PIECE, &mut source, &LIQUID, &quit, empty)
            .is_some()
    );
    assert_eq!(source.reads, 6);
}

#[test]
fn dense_tile_reductions_keep_native_wet_contacts_on_both_sides() {
    let [x, _, z] = PIECE.key.origin();
    let mut source = Sampler::new(|wx, wz| {
        match (wx - x, wz - z) {
            // West has a water contact on the center. East has a dry
            // center with a saved ledge facing the neighboring water.
            (0, 12) | (64, 24) => ocean(),
            (60, 24) => col(&[(1, 3, 1), (5, 7, 1)]),
            _ => col(&[(0, 1, 1)]),
        }
    });
    let mut cache = Grids::default();
    let mut attempt = 0;
    cache
        .build(
            PIECE,
            &mut source,
            &LIQUID,
            &AtomicBool::new(false),
            |columns, _| {
                assert_eq!(columns[edge_cell(0, 3)], ocean());
                assert_eq!(columns[edge_cell(1, 6)], col(&[(1, 3, 1), (5, 7, 1)]));
                attempt += 1;
                // Exercise each first-pass reduction and the exceptional dry-rim path.
                (attempt == 6).then(SectionMesh::default)
            },
        )
        .unwrap();
    assert_eq!(attempt, 6);
    assert_eq!(source.reads.len(), 5);
}

#[test]
fn maxless_reader_cache_limits_apply_to_the_pair() {
    let mut readers = [Grids::new(2), Grids::new(2)];
    let grid = Rc::new(vec![ocean(); COUNT]);
    for cache in &mut readers {
        for x in 0..128 {
            cache.retain(
                Piece {
                    key: TileKey { x, ..PIECE.key },
                    ..PIECE
                },
                &grid,
            );
        }
        assert_eq!(cache.tiles.len(), CACHE_TILES / 2);
        assert_eq!(cache.tiles.back().unwrap().0.key.x, 127);
    }
    assert!(readers.iter().map(|c| c.bytes).sum::<usize>() <= CACHE_BYTES);
}

#[test]
fn edge_cache_accounts_for_reserved_spans_and_never_wraps_the_world_border() {
    let mut grids = Grids::default();
    let mut large = vec![Column::default(); COUNT];
    large[0]
        .spans
        .reserve(CACHE_BYTES / std::mem::size_of::<Span>() + 1);
    grids.retain(PIECE, &Rc::new(large));
    assert_eq!(grids.bytes, 0);
    let grid = Rc::new(vec![ocean(); COUNT]);
    for x in 0..128 {
        grids.retain(
            Piece {
                key: TileKey { x, ..PIECE.key },
                ..PIECE
            },
            &grid,
        );
    }
    assert_eq!(grids.tiles.len(), CACHE_TILES);
    assert!(grids.bytes <= CACHE_BYTES);
    for side in 0..4 {
        let limit = if side % 2 == 0 { i32::MIN } else { i32::MAX };
        let mut p = PIECE;
        if side < 2 {
            p.key.x = limit.div_euclid(p.key.size());
        } else {
            p.key.z = limit.div_euclid(p.key.size());
        }
        assert!(neighbor(p, side).is_none());
    }
}

#[test]
fn an_over_budget_edited_tile_preserves_its_waterfall_at_the_real_quad_cap() {
    let [x, _, z] = PIECE.key.origin();
    let mut source = Sampler::new(|wx, wz| {
        let (dx, dz) = (wx - x, wz - z);
        if (dx, dz) == (0, 28) {
            return ocean();
        }
        if !(0..64).contains(&dx) || !(0..64).contains(&dz) {
            return if (dx, dz) == (-4, 28) {
                col(&[(-8, 0, 1), (0, 4, 2)])
            } else {
                Column::default()
            };
        }
        let phase = ((dx / 4 + dz / 4) & 1) as i16;
        col(&(0_i16..44)
            .map(|k| (2 * k + phase, 2 * k + phase + 1, 1))
            .collect::<Vec<_>>())
    });
    let mut attempted = Vec::new();
    let mut cache = Grids::default();
    let mesh = cache
        .build(
            PIECE,
            &mut source,
            &LIQUID,
            &AtomicBool::new(false),
            |columns, edges| {
                let m = vertical_water_fixture(PIECE.key, columns, edges);
                let size = (m.solid.len() + m.translucent.len()) / 4;
                attempted.push(size);
                (size <= super::super::MAX_QUADS).then_some(m)
            },
        )
        .unwrap();
    assert!(attempted[0] > super::super::MAX_QUADS);
    assert!(water_side(&mesh, 0, 7, 6.5));
    assert!(!water_side(&mesh, 0, 7, 1.5));
}
