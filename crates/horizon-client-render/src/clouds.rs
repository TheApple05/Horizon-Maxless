//! Cloud visibility and flat/fancy cell geometry (`CloudRenderer`).
/// `EnvironmentAttributes.CLOUD_HEIGHT`'s default, and the overworld's `visual/cloud_height`.
pub const CLOUD_HEIGHT: f32 = 192.33;

/// Whether the cloud color has any packed alpha (vanilla gates the clouds on it).
pub fn has_color(alpha: f32) -> bool {
    (alpha.clamp(0.0, 1.0) * 255.0) as u8 > 0
}

/// `LevelRenderer`: skip OFF clouds and colors with no packed alpha.
pub fn visible(mode: &str, alpha: f32) -> bool {
    mode != "false" && has_color(alpha)
}

/// `compute_cloud_color`'s answer: the edited colour replaces the game's only when every
/// component is finite and in 0..=1; otherwise the game's whole colour stays.
pub fn accepted_color(original: [f32; 4], edited: [f32; 4]) -> [f32; 4] {
    if edited
        .iter()
        .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
    {
        edited
    } else {
        original
    }
}

/// `buildFlatCell`: bottom plane, in both windings for the culled cloud pipeline.
pub fn flat_cell(x: f32, z: f32, bottom: f32) -> [[[f32; 3]; 4]; 2] {
    let p = [
        [x + 12.0, bottom, z],
        [x + 12.0, bottom, z + 12.0],
        [x, bottom, z + 12.0],
        [x, bottom, z],
    ];
    [p, [p[3], p[2], p[1], p[0]]]
}

/// Direction order is DOWN, UP, NORTH, SOUTH, WEST, EAST; inward faces use bits 6..12.
pub fn face_mask(x: i32, z: i32, bottom: f32, empty: [bool; 4]) -> u16 {
    let mut mask = 0;
    if bottom <= 0.0 {
        mask |= 1 << 1;
    }
    if bottom + 4.0 >= 0.0 {
        mask |= 1;
    }
    for (i, visible) in [z > 0, z < 0, x > 0, x < 0].into_iter().enumerate() {
        if empty[i] && visible {
            mask |= 1 << (i + 2);
        }
    }
    if x.abs() <= 1 && z.abs() <= 1 {
        mask |= 63 << 6;
    }
    mask
}

/// Exterior faces first, then reversed interior faces, in vanilla emission order.
pub fn faces(mask: u16) -> impl Iterator<Item = (u8, bool)> {
    [1, 0, 2, 3, 4, 5]
        .into_iter()
        .filter(move |d| mask & (1 << d) != 0)
        .map(|d| (d, false))
        .chain(
            (0..6)
                .filter(move |d| mask & (1 << (d + 6)) != 0)
                .map(|d| (d, true)),
        )
}

/// `CloudRenderer.prepare`: the cell radius for the Cloud Distance option
/// (in chunks), independent of the render distance.
pub fn radius_cells(cloud_range_chunks: i32) -> i32 {
    ((cloud_range_chunks * 16) as f32 / 12.0).ceil() as i32
}

/// Cells the mesh's origin snaps to. The mesh is a window on the cloud pattern around the
/// camera's cell, so it used to be rebuilt, and the whole array re-uploaded, on every cell
/// crossed: 6.5 MB, about 11 ms at the default 128-chunk range, the worst frame of a flight.
/// Anchoring the origin to a coarser grid rebuilds it once every `SNAP_CELLS` cells instead,
/// and `Uniform::offset` carries the remaining shift. The ring of cells the shift can leave
/// uncovered at the far side lies past the cloud fog end, where the cloud fade has already
/// taken the alpha to 0 (`entity.wgsl`'s `fs_entity`), so the extra cells cost only the
/// vertices they add.
const SNAP_CELLS: i64 = 4;

/// From this many cells a rebuild shares them with the frame's helper threads
/// (`crate::par::extend_frame`): a few hundred microseconds of cells on one core, where waking
/// the helpers costs tens. The default 128-chunk range walks about 96,000, a rebuild of
/// milliseconds on the frame that crosses a snap cell.
const SHARED_CELLS: usize = 16_384;

#[derive(Clone)]
pub struct CellIter {
    radius: i32,
    ring: i32,
    x: i32,
    pending_z: Option<i32>,
}

impl CellIter {
    pub fn new(radius: i32) -> Self {
        Self {
            radius,
            ring: 0,
            x: 0,
            pending_z: None,
        }
    }
}

impl Iterator for CellIter {
    type Item = (i32, i32);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(z) = self.pending_z.take() {
            let x = self.x;
            self.x += 1;
            return Some((x, z));
        }
        let r2 = self.radius * self.radius;
        while self.ring <= 2 * self.radius {
            let min_abs = self.ring - self.radius;
            while self.x <= self.ring {
                if min_abs > 0 && self.x > -min_abs && self.x < min_abs {
                    self.x = min_abs;
                }
                let x = self.x;
                let z = self.ring - x.abs();
                if z <= self.radius && x * x + z * z <= r2 {
                    if z != 0 {
                        self.pending_z = Some(z);
                        return Some((x, -z));
                    } else {
                        self.x += 1;
                        return Some((x, 0));
                    }
                }
                self.x += 1;
            }
            self.ring += 1;
            self.x = -self.ring;
        }
        None
    }
}

/// CloudRenderer builds cells in expanding Manhattan rings, nearest first.
pub fn cells(radius: i32) -> CellIter {
    CellIter::new(radius)
}

/// Per-frame cloud inputs. Resources are immutable for the renderer's lifetime:
/// resource-pack reloads replace the renderer and its cache together.
pub struct Input<'a> {
    pub texture: &'a (u32, u32, Vec<bool>),
    pub uv: [f32; 2],
    pub camera: glam::DVec3,
    /// Camera-sampled `visual/cloud_height` (`EnvironmentAttributes.CLOUD_HEIGHT`).
    pub height: f32,
    pub time: i64,
    pub partial_tick: f64,
    pub range: i32,
    pub fast: bool,
    pub color: [f32; 4],
}

#[derive(Debug, PartialEq, Eq)]
struct MeshKey {
    cell_x: i64,
    cell_z: i64,
    radius: i32,
    fast: bool,
    // The two vertical face tests include both surfaces at the boundaries.
    top: bool,
    bottom: bool,
    deck: Option<DeckOrder>,
    // The camera's cell within the snapped origin's, for the 3x3 cells whose inward
    // faces are drawn. Only read while the camera is inside the layer.
    sub_x: i32,
    sub_z: i32,
}

// Keep selection independent of the moving window. Each face has
// two exterior views, from the snapped origin, and 4 x 4 interior views,
// from the camera's subcell. The texture determines which walls exist.
const SUBCELLS: usize = SNAP_CELLS as usize;
// Outside a layer the same mesh is drawn for every camera cell in a
// snapped square. Include the union of their outward walls. This renderer
// swaps the mesh at the snap, so there is no extra frame of drift.
#[inline]
fn wall_mask(x: i32, z: i32, inside: bool) -> u8 {
    let last = if inside { 0 } else { SUBCELLS as i32 - 1 };
    (u8::from(z > 0) << 2)
        | (u8::from(z < last) << 3)
        | (u8::from(x > 0) << 4)
        | (u8::from(x < last) << 5)
}

const INSIDE: usize = SUBCELLS * SUBCELLS;
const BELOW: usize = INSIDE;
const ABOVE: usize = INSIDE + 1;
const ALL_VIEWS: u32 = (1 << (INSIDE + 2)) - 1;

// Beyond [-2, SUBCELLS+1] both the facing and the 3 x 3 inward tests
// are constant, so one small table covers every radius and texture.
const SPAN: usize = SUBCELLS + 4;
type DeckViews = [[[u32; 7]; SPAN]; SPAN];

static DECK_VIEWS: std::sync::LazyLock<DeckViews> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|z| {
        std::array::from_fn(|x| {
            let mut visible = [0u32; 7];
            for view in 0..INSIDE + 2 {
                let (sx, sz, bottom) = match view {
                    BELOW => (0, 0, 1.0),
                    ABOVE => (0, 0, -5.0),
                    _ => (view % SUBCELLS, view / SUBCELLS, -1.0),
                };
                let dx = x as i32 - 2 - sx as i32;
                let dz = z as i32 - 2 - sz as i32;
                let faces = face_mask(dx, dz, bottom, [false; 4])
                    | u16::from(wall_mask(dx, dz, view < INSIDE));
                for (direction, mask) in visible.iter_mut().enumerate() {
                    if faces & (1 << direction) != 0 {
                        *mask |= 1 << view;
                    }
                }
            }
            visible
        })
    })
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeckOrder {
    Classic,
    Sectors,
}

impl MeshKey {
    fn repeat(&mut self, uniform: &mut Uniform, order: DeckOrder) {
        let view = if !self.top {
            BELOW
        } else if !self.bottom {
            ABOVE
        } else {
            self.sub_z as usize * SUBCELLS + self.sub_x as usize
        };
        // Exact integral float, including the largest one-hot selector.
        uniform.offset[3] = (1u32 << view) as f32;
        self.deck = Some(order);
        self.top = true;
        self.bottom = true;
        self.sub_x = 0;
        self.sub_z = 0;
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Uniform {
    offset: [f32; 4],
    colors: [[f32; 4]; 4],
    // The same atlas texel on every corner of every cloud face.
    uv: [f32; 4],
}

impl Uniform {
    #[inline]
    pub fn offset(&self) -> [f32; 3] {
        [self.offset[0], self.offset[1], self.offset[2]]
    }

    #[inline]
    pub fn alpha(&self) -> f32 {
        self.colors[0][3]
    }
}

/// How far the clouds have drifted, in ticks: the game time within one trip across the cloud
/// texture (`width` cells of 400 ticks), plus the partial tick (`CloudRenderer.prepare`).
pub fn drift(time: i64, partial_tick: f64, width: u32) -> f64 {
    time.rem_euclid(i64::from(width) * 400) as f64 + partial_tick
}

impl Input<'_> {
    /// The vertical offset and exterior face tests for the cloud parity probe.
    #[cfg(feature = "test-support")]
    pub fn layer_state(&self) -> (f32, bool, bool) {
        let (key, uniform) = self.state();
        (uniform.offset[1], key.top, key.bottom)
    }

    /// `CloudRenderer.prepare`: offset the sampled layer by the camera's double-precision
    /// position before narrowing it to a float for both the mesh and the shader.
    fn state(&self) -> (MeshKey, Uniform) {
        let (w, h, _) = self.texture;
        let offset = drift(self.time, self.partial_tick, *w);
        let mut x = self.camera.x + offset * 0.030_000_001;
        let mut z = self.camera.z + 3.96;
        let (tw, th) = (f64::from(*w) * 12.0, f64::from(*h) * 12.0);
        x -= (x / tw).floor() * tw;
        z -= (z / th).floor() * th;
        let cell_x = (x / 12.0).floor() as i64 / SNAP_CELLS * SNAP_CELLS;
        let cell_z = (z / 12.0).floor() as i64 / SNAP_CELLS * SNAP_CELLS;
        let bottom = (f64::from(self.height) - self.camera.y) as f32;
        // In fast mode every filled cell emits the same flat double-sided quad regardless of
        // camera height, so vertical movement through the cloud layer needs no mesh rebuild.
        let (top, bottom_face, sub_x, sub_z) = if self.fast {
            (false, false, 0, 0)
        } else {
            let top = bottom <= 0.0;
            let bottom_face = bottom + 4.0 >= 0.0;
            // Inside the layer, the camera cell selects both the nearby
            // inward faces and the outward walls. Outside it wall_mask
            // covers the entire snapped square.
            let (sub_x, sub_z) = if top && bottom_face {
                (
                    (x / 12.0).floor() as i32 - cell_x as i32,
                    (z / 12.0).floor() as i32 - cell_z as i32,
                )
            } else {
                (0, 0)
            };
            (top, bottom_face, sub_x, sub_z)
        };
        let key = MeshKey {
            cell_x,
            cell_z,
            // One more ring than the range, for the cells the snapped origin can uncover.
            radius: radius_cells(self.range) + SNAP_CELLS as i32,
            fast: self.fast,
            top,
            bottom: bottom_face,
            deck: None,
            sub_x,
            sub_z,
        };
        let colors = [1.0, 0.7, 0.8, 0.9].map(|shade| {
            let [r, g, b, a] = self.color;
            [r * shade, g * shade, b * shade, a]
                .map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8 as f32 / 255.0)
        });
        (
            key,
            Uniform {
                offset: [
                    -(x - cell_x as f64 * 12.0) as f32,
                    bottom,
                    -(z - cell_z as f64 * 12.0) as f32,
                    0.0,
                ],
                colors,
                uv: [self.uv[0], self.uv[1], 0.0, 0.0],
            },
        )
    }
}

const CELL_FILLED: u8 = 0x80;

/// Precomputed per-texel occupancy and 4-neighbour emptiness bits for the cloud
/// texture. Replaces 5 wrapped lookups (and 10 `i64::rem_euclid` divisions) per
/// filled cell with a single byte load from an L2-resident table (64 KiB for
/// vanilla's 256×256 texture).
struct CloudMask {
    w: u32,
    h: u32,
    source_ptr: usize,
    source_len: usize,
    filled_count: u32,
    /// `0` for empty cells; `CELL_FILLED` plus bits 2..=5 for empty north/south/west/east
    /// neighbours (matching `face_mask` direction bits).
    bits: Box<[u8]>,
}

impl CloudMask {
    /// Visit filled cells in Manhattan-ring order, whatever the emitted element type.
    fn emit<T: Send>(
        &self,
        key: &MeshKey,
        cells: &[(i16, i16)],
        wrap_x: &mut Vec<usize>,
        wrap_z: &mut Vec<usize>,
        out: &mut Vec<T>,
        emit: impl Fn(&mut Vec<T>, i16, i16, u8) + Sync,
    ) {
        let share = cells.len() >= SHARED_CELLS;
        let (w, h) = (self.w, self.h);
        if w.is_power_of_two() && h.is_power_of_two() {
            let base_x = key.cell_x.rem_euclid(i64::from(w)) as usize;
            let base_z = key.cell_z.rem_euclid(i64::from(h)) as usize;
            let w_mask = (w - 1) as usize;
            let h_mask = (h - 1) as usize;
            let shift = w.trailing_zeros();
            crate::par::extend_frame(cells, share, out, |part, out| {
                for &(dx, dz) in part {
                    let tx = base_x.wrapping_add(dx as isize as usize) & w_mask;
                    let tz = base_z.wrapping_add(dz as isize as usize) & h_mask;
                    let bits = self.bits[(tz << shift) | tx];
                    if bits != 0 {
                        emit(out, dx, dz, bits);
                    }
                }
            });
        } else {
            let r = key.radius.max(0);
            let span = (2 * r + 1) as usize;
            for (wrap, origin, period, stride) in [
                (&mut *wrap_x, key.cell_x, w, 1),
                (&mut *wrap_z, key.cell_z, h, w as usize),
            ] {
                let mut value = (origin - i64::from(r)).rem_euclid(i64::from(period)) as usize;
                wrap.clear();
                wrap.reserve(span);
                for _ in 0..span {
                    wrap.push(value * stride);
                    value += 1;
                    if value == period as usize {
                        value = 0;
                    }
                }
            }
            crate::par::extend_frame(cells, share, out, |part, out| {
                for &(dx, dz) in part {
                    let at =
                        wrap_z[(i32::from(dz) + r) as usize] + wrap_x[(i32::from(dx) + r) as usize];
                    let bits = self.bits[at];
                    if bits != 0 {
                        emit(out, dx, dz, bits);
                    }
                }
            });
        }
    }

    fn matches(&self, texture: &(u32, u32, Vec<bool>)) -> bool {
        self.w == texture.0
            && self.h == texture.1
            && self.source_ptr == texture.2.as_ptr() as usize
            && self.source_len == texture.2.len()
    }

    fn build(texture: &(u32, u32, Vec<bool>)) -> Self {
        let (w, h, cells) = texture;
        let (w_usize, h_usize) = (*w as usize, *h as usize);
        let total = w_usize.saturating_mul(h_usize);
        if total == 0 || cells.len() < total {
            return Self {
                w: *w,
                h: *h,
                source_ptr: cells.as_ptr() as usize,
                source_len: cells.len(),
                filled_count: 0,
                bits: Box::new([]),
            };
        }
        let mut bits = vec![0u8; total].into_boxed_slice();
        let mut filled_count = 0u32;
        for tz in 0..h_usize {
            let row = tz * w_usize;
            let row_n = (if tz == 0 { h_usize - 1 } else { tz - 1 }) * w_usize;
            let row_s = (if tz + 1 == h_usize { 0 } else { tz + 1 }) * w_usize;
            for tx in 0..w_usize {
                if !cells[row + tx] {
                    continue;
                }
                let tx_w = if tx == 0 { w_usize - 1 } else { tx - 1 };
                let tx_e = if tx + 1 == w_usize { 0 } else { tx + 1 };
                let mut b = CELL_FILLED;
                if !cells[row_n + tx] {
                    b |= 1 << 2;
                }
                if !cells[row_s + tx] {
                    b |= 1 << 3;
                }
                if !cells[row + tx_w] {
                    b |= 1 << 4;
                }
                if !cells[row + tx_e] {
                    b |= 1 << 5;
                }
                bits[row + tx] = b;
                filled_count += 1;
            }
        }
        Self {
            w: *w,
            h: *h,
            source_ptr: cells.as_ptr() as usize,
            source_len: cells.len(),
            filled_count,
            bits,
        }
    }
}

/// Number of clockwise angular pie sectors partitioning the cloud disc around `(0, 0)`.
/// Because a camera frustum cuts a single arc through the disc, visible sectors coalesce
/// into 1–2 contiguous index ranges (1–2 `draw_indexed` calls per pass) while still
/// culling ~70–75% of cloud vertices outside the camera's field of view.
const SECTOR_COUNT: usize = 16;

/// A contiguous index range in [`Mesh::tile_indices`] for one angular sector of the cloud slab.
/// Bounds are in mesh-local coordinates; add [`Uniform::offset`] per frame for camera-relative AABB.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CloudTile {
    pub min_x: f32,
    pub max_x: f32,
    pub min_z: f32,
    pub max_z: f32,
    pub first_index: u32,
    pub index_count: u32,
}

/// One native repeated-deck quad. Four corner bits for each of X, Y and Z
/// describe its winding, followed by two shade bits and the 18 hidden views.
/// The shader expands one instance with the ordinary six quad indices.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct DeckFace {
    cell: [i16; 2],
    shape: u32,
}

const _: () = assert!(INSIDE + 2 + 14 <= u32::BITS as usize);
const _: () = assert!(std::mem::size_of::<DeckFace>() == 8);

impl DeckFace {
    const BUFFER: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Self>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &wgpu::vertex_attr_array![0 => Sint16x2, 1 => Uint32],
    };

    fn bounds(self) -> [f32; 4] {
        let axis = |cell: i16, corners: u32| {
            let lo = f32::from(cell) * 12.0;
            let hi = lo + 12.0;
            [
                if corners == 15 { hi } else { lo },
                if corners == 0 { lo } else { hi },
            ]
        };
        let [min_x, max_x] = axis(self.cell[0], self.shape & 15);
        let [min_z, max_z] = axis(self.cell[1], (self.shape >> 8) & 15);
        [min_x, max_x, min_z, max_z]
    }
}

pub(crate) const DECK_BUFFERS: [Option<wgpu::VertexBufferLayout<'static>>; 1] =
    [Some(DeckFace::BUFFER)];

// Each four-bit mask tells which corners are on the high edge of one
// axis, read from least significant bit (first vertex) to most significant.
// Inward faces have the same shade as their exterior and reversed winding.
const fn deck_shapes() -> [u32; 12] {
    let exterior = [
        (0b0011u32, 0b0000u32, 0b0110u32, 1), // DOWN
        (0b1100, 0b1111, 0b0110, 0),          // UP
        (0b1100, 0b0110, 0b0000, 2),          // NORTH
        (0b0011, 0b0110, 0b1111, 2),          // SOUTH
        (0b0000, 0b0110, 0b0011, 3),          // WEST
        (0b1111, 0b0110, 0b1100, 3),          // EAST
    ];
    let mut shapes = [0; 12];
    let mut i = 0;
    while i < 6 {
        let (x, y, z, shade) = exterior[i];
        shapes[i] = x | (y << 4) | (z << 8) | (shade << 12);
        shapes[i + 6] = (x.reverse_bits() >> 28)
            | ((y.reverse_bits() >> 28) << 4)
            | ((z.reverse_bits() >> 28) << 8)
            | (shade << 12);
        i += 1;
    }
    shapes
}

#[inline]
fn emit_deck_cell(table: &DeckViews, out: &mut Vec<DeckFace>, dx: i16, dz: i16, sides: u8) {
    const SHAPES: [u32; 12] = deck_shapes();
    let index = |v: i16| (i32::from(v) + 2).clamp(0, SPAN as i32 - 1) as usize;
    let visible = &table[index(dz)][index(dx)];
    let mut push = |dir: usize, views: u32| {
        out.push(DeckFace {
            cell: [dx, dz],
            shape: SHAPES[dir] | ((ALL_VIEWS ^ views) << 14),
        });
    };
    for dir in [1, 0, 2, 3, 4, 5] {
        if (sides | 3) & (1 << dir) != 0 && visible[dir] != 0 {
            push(dir, visible[dir]);
        }
    }
    if visible[6] != 0 {
        for dir in 6..12 {
            push(dir, visible[6]);
        }
    }
}

/// The cloud cells around a snapped origin, rebuilt when the key changes: once every
/// [`SNAP_CELLS`] cells the camera crosses, and every cell while the camera is inside the
/// layer, where the inward faces follow it. Repeated decks precompute those views in a
/// single mesh. The renderer copies the vertices to the GPU only on a rebuild.
#[derive(Default)]
pub(crate) struct Mesh {
    key: Option<MeshKey>,
    cells: Vec<(i16, i16)>,
    cached_radius: Option<i32>,
    mask: Option<CloudMask>,
    wrap_x: Vec<usize>,
    wrap_z: Vec<usize>,
    pub vertices: Vec<crate::mesher::Vertex>,
    // Only OIT needs the second, sector-ordered copy.
    pub deck_faces: Vec<DeckFace>,
    near_cell: Option<[i16; 2]>,
    pub tile_indices: Vec<u32>,
    tiles: Vec<CloudTile>,
    quad_tile: Vec<u8>,
}

#[inline(always)]
fn push_quad(
    vertices: &mut Vec<crate::mesher::Vertex>,
    p: [[f32; 3]; 4],
    shade: u32,
    normal: [i8; 4],
    uv: [f32; 2],
) {
    let make = |pos| crate::mesher::Vertex {
        normal,
        pos,
        uv,
        layer: 4,
        color: u32::MAX,
        light: shade,
        glint_uv: [0.0, 0.0],
    };
    vertices.extend_from_slice(&[make(p[0]), make(p[1]), make(p[2]), make(p[3])]);
}

#[cold]
fn emit_inward_faces(vertices: &mut Vec<crate::mesher::Vertex>, x0: f32, z0: f32, uv: [f32; 2]) {
    let x1 = x0 + 12.0;
    let z1 = z0 + 12.0;
    const Y0: f32 = 0.0;
    const Y1: f32 = 4.0;
    // Vanilla inward emission order is directions 0..6 with reversed winding and inverted normals.
    let faces = [
        (
            [[x0, Y0, z0], [x0, Y0, z1], [x1, Y0, z1], [x1, Y0, z0]],
            1,
            [0, 127, 0, 0],
        ),
        (
            [[x1, Y1, z0], [x1, Y1, z1], [x0, Y1, z1], [x0, Y1, z0]],
            0,
            [0, -127, 0, 0],
        ),
        (
            [[x1, Y0, z0], [x1, Y1, z0], [x0, Y1, z0], [x0, Y0, z0]],
            2,
            [0, 0, 127, 0],
        ),
        (
            [[x0, Y0, z1], [x0, Y1, z1], [x1, Y1, z1], [x1, Y0, z1]],
            2,
            [0, 0, -127, 0],
        ),
        (
            [[x0, Y0, z0], [x0, Y1, z0], [x0, Y1, z1], [x0, Y0, z1]],
            3,
            [127, 0, 0, 0],
        ),
        (
            [[x1, Y0, z1], [x1, Y1, z1], [x1, Y1, z0], [x1, Y0, z0]],
            3,
            [-127, 0, 0, 0],
        ),
    ];
    for (p, shade, normal) in faces {
        push_quad(vertices, p, shade, normal, uv);
    }
}

#[inline(always)]
fn emit_fancy_cell(
    vertices: &mut Vec<crate::mesher::Vertex>,
    vert_mask: u8,
    side_bits: u8,
    rel: [i32; 2],
    pos: [f32; 2],
    uv: [f32; 2],
) {
    let [x0, z0] = pos;
    let x1 = x0 + 12.0;
    let z1 = z0 + 12.0;
    const Y0: f32 = 0.0;
    const Y1: f32 = 4.0;
    if vert_mask & (1 << 1) != 0 {
        push_quad(
            vertices,
            [[x0, Y1, z0], [x0, Y1, z1], [x1, Y1, z1], [x1, Y1, z0]],
            0,
            [0, 127, 0, 0],
            uv,
        );
    }
    if vert_mask & 1 != 0 {
        push_quad(
            vertices,
            [[x1, Y0, z0], [x1, Y0, z1], [x0, Y0, z1], [x0, Y0, z0]],
            1,
            [0, -127, 0, 0],
            uv,
        );
    }
    let [rel_x, rel_z] = rel;
    let sides = side_bits & wall_mask(rel_x, rel_z, vert_mask == 3);
    if sides != 0 {
        if sides & (1 << 2) != 0 {
            push_quad(
                vertices,
                [[x0, Y0, z0], [x0, Y1, z0], [x1, Y1, z0], [x1, Y0, z0]],
                2,
                [0, 0, -127, 0],
                uv,
            );
        }
        if sides & (1 << 3) != 0 {
            push_quad(
                vertices,
                [[x1, Y0, z1], [x1, Y1, z1], [x0, Y1, z1], [x0, Y0, z1]],
                2,
                [0, 0, 127, 0],
                uv,
            );
        }
        if sides & (1 << 4) != 0 {
            push_quad(
                vertices,
                [[x0, Y0, z1], [x0, Y1, z1], [x0, Y1, z0], [x0, Y0, z0]],
                3,
                [-127, 0, 0, 0],
                uv,
            );
        }
        if sides & (1 << 5) != 0 {
            push_quad(
                vertices,
                [[x1, Y0, z0], [x1, Y1, z0], [x1, Y1, z1], [x1, Y0, z1]],
                3,
                [127, 0, 0, 0],
                uv,
            );
        }
    }
    if rel_x.abs() <= 1 && rel_z.abs() <= 1 {
        emit_inward_faces(vertices, x0, z0, uv);
    }
}

#[inline(always)]
fn emit_flat_cell(vertices: &mut Vec<crate::mesher::Vertex>, x0: f32, z0: f32, uv: [f32; 2]) {
    let x1 = x0 + 12.0;
    let z1 = z0 + 12.0;
    let make = |pos| crate::mesher::Vertex {
        normal: [0; 4],
        pos,
        uv,
        layer: 4,
        color: u32::MAX,
        light: 0,
        glint_uv: [0.0, 0.0],
    };
    let v0 = make([x1, 0.0, z0]);
    let v1 = make([x1, 0.0, z1]);
    let v2 = make([x0, 0.0, z1]);
    let v3 = make([x0, 0.0, z0]);
    vertices.extend_from_slice(&[v0, v1, v2, v3, v3, v2, v1, v0]);
}

impl Mesh {
    /// Returns true only when vertices must be uploaded. Sub-cell motion and
    /// color changes update only the uniform, as in CloudRenderer.prepare.
    /// Builds the mesh again on the next `prepare`, as for new clouds: its vertices did not
    /// reach the GPU.
    pub fn forget(&mut self) {
        self.key = None;
    }

    /// Spatial tiles partitioning [`Self::tile_indices`], ordered nearest-first from the slab center.
    pub fn tiles(&self) -> &[CloudTile] {
        &self.tiles
    }

    /// Top Y height of the cloud slab in mesh-local coordinates (`0.0` for fast, `4.0` for fancy).
    pub fn tile_top(&self) -> f32 {
        if self.key.as_ref().is_some_and(|k| k.fast) {
            0.0
        } else {
            4.0
        }
    }

    pub fn compact(&self) -> bool {
        self.key.as_ref().is_some_and(|key| key.deck.is_some())
    }

    pub fn quad_count(&self) -> u32 {
        match self.key.as_ref().and_then(|k| k.deck) {
            Some(DeckOrder::Classic) => self.deck_faces.len() as u32,
            Some(DeckOrder::Sectors) => (self.deck_faces.len() / 2) as u32,
            None => (self.vertices.len() / 4) as u32,
        }
    }

    /// Classic blends with depth writes. Follow the camera for the first
    /// eight rings (Horizon #32879) without rebuilding the entire cloud
    /// layer. The repeated mesh already contains all sixteen inside views.
    /// Return the length of the changed prefix in instances.
    pub fn order_near_deck(&mut self, uniform: &Uniform, rebuilt: bool) -> usize {
        if self.key.as_ref().and_then(|k| k.deck) != Some(DeckOrder::Classic) {
            return 0;
        }
        let [ox, bottom, oz, selector] = uniform.offset;
        let view = (selector as u32).trailing_zeros() as usize;
        let near = if view < INSIDE {
            Some([(view % SUBCELLS) as i16, (view / SUBCELLS) as i16])
        } else if (-4.5..=0.5).contains(&bottom) {
            // Use the shader's floating-point offset just outside the slab.
            Some([ox, oz].map(|v| ((-v / 12.) as i16).clamp(0, SUBCELLS as i16 - 1)))
        } else {
            None
        };
        if !rebuilt && self.near_cell == near {
            return 0;
        }
        self.near_cell = near;
        // The furthest camera cell is three cells away on each axis.
        // Keep the affected prefix closed under every reordering.
        const RING: i16 = 8;
        const PREFIX: i16 = RING + 2 * (SUBCELLS as i16 - 1);
        let end = self
            .deck_faces
            .partition_point(|f| f.cell[0].abs() + f.cell[1].abs() <= PREFIX);
        let faces = &mut self.deck_faces[..end];
        let [cx, cz] = near.unwrap_or([0, 0]);
        // A stable sort preserves the winding order within each cell.
        faces.sort_by_key(|f| {
            let [x, z] = f.cell;
            let d = (x - cx).abs() + (z - cz).abs();
            if near.is_some() && d <= RING {
                (0, d, x, z)
            } else {
                (1, x.abs() + z.abs(), x, z)
            }
        });
        // The packed faces share their clip masks between decks. Outside,
        // the near plane can still see a 3x3 set of inward faces for half
        // a block. Select the actual cell, then hide all inward faces once
        // clear. Only change the two exterior bits. Keep both cap tests.
        const SHAPES: [u32; 12] = deck_shapes();
        const OUTSIDE: u32 = 3 << (14 + INSIDE);
        let hidden = 1u32 << (14 + cz as usize * SUBCELLS + cx as usize);
        for f in &mut *faces {
            let shape = f.shape & 0x3fff;
            if shape == SHAPES[0] || shape == SHAPES[1] {
                continue;
            }
            let [x, z] = f.cell;
            let hide = if near.is_some() && (x - cx).abs() + (z - cz).abs() <= RING {
                f.shape & hidden != 0
            } else {
                SHAPES[6..].contains(&shape)
            };
            f.shape = (f.shape & !OUTSIDE) | if hide { OUTSIDE } else { 0 };
        }
        end
    }

    fn rebuild_tiles(&mut self, key: &MeshKey) {
        let repeated = key.deck.is_some();
        self.tiles.clear();
        self.tile_indices.clear();
        let quads = if repeated {
            self.deck_faces.len()
        } else {
            self.vertices.len() / 4
        };
        if quads == 0 {
            self.tile_indices.shrink_to_fit();
            self.quad_tile.clear();
            self.quad_tile.shrink_to_fit();
            return;
        }
        if key.deck == Some(DeckOrder::Classic) {
            // Classic always submits the complete disc in blend order.
            // A single conservative box suffices for rejecting the slab.
            let r = key.radius as f32 * 12.;
            self.tiles.push(CloudTile {
                min_x: -r,
                min_z: -r,
                max_x: r + 12.,
                max_z: r + 12.,
                first_index: 0,
                index_count: quads as u32 * 6,
            });
            self.quad_tile.clear();
            self.quad_tile.shrink_to_fit();
            if self.deck_faces.capacity() > (quads * 2).max(4096) {
                self.deck_faces.shrink_to(quads + quads / 4);
            }
            return;
        }
        let inv_tau = SECTOR_COUNT as f32 / std::f32::consts::TAU;
        let mut counts = [0u32; SECTOR_COUNT];
        let mut min_x = [f32::INFINITY; SECTOR_COUNT];
        let mut max_x = [f32::NEG_INFINITY; SECTOR_COUNT];
        let mut min_z = [f32::INFINITY; SECTOR_COUNT];
        let mut max_z = [f32::NEG_INFINITY; SECTOR_COUNT];
        self.quad_tile.clear();
        self.quad_tile.reserve(quads);
        for q in 0..quads {
            let [qmin_x, qmax_x, qmin_z, qmax_z] = if repeated {
                self.deck_faces[q].bounds()
            } else {
                let v = &self.vertices[q * 4..q * 4 + 4];
                let qmin_x = v[0].pos[0]
                    .min(v[1].pos[0])
                    .min(v[2].pos[0])
                    .min(v[3].pos[0]);
                let qmax_x = v[0].pos[0]
                    .max(v[1].pos[0])
                    .max(v[2].pos[0])
                    .max(v[3].pos[0]);
                let qmin_z = v[0].pos[2]
                    .min(v[1].pos[2])
                    .min(v[2].pos[2])
                    .min(v[3].pos[2]);
                let qmax_z = v[0].pos[2]
                    .max(v[1].pos[2])
                    .max(v[2].pos[2])
                    .max(v[3].pos[2]);
                [qmin_x, qmax_x, qmin_z, qmax_z]
            };
            let cx = 0.5 * (qmin_x + qmax_x);
            let cz = 0.5 * (qmin_z + qmax_z);
            // Map angle in [-PI, PI] into clockwise sector 0..SECTOR_COUNT so
            // frustum-visible sectors form a single contiguous arc (at most 2
            // ranges across the wrap boundary).
            let angle = cz.atan2(cx) + std::f32::consts::PI;
            let s = ((angle * inv_tau) as usize).min(SECTOR_COUNT - 1);
            self.quad_tile.push(s as u8);
            counts[s] += 1;
            min_x[s] = min_x[s].min(qmin_x);
            max_x[s] = max_x[s].max(qmax_x);
            min_z[s] = min_z[s].min(qmin_z);
            max_z[s] = max_z[s].max(qmax_z);
        }
        let mut write_pos = [0usize; SECTOR_COUNT];
        let mut cursor = 0u32;
        for s in 0..SECTOR_COUNT {
            if counts[s] == 0 {
                continue;
            }
            let idx_count = counts[s] * 6;
            write_pos[s] = cursor as usize;
            self.tiles.push(CloudTile {
                min_x: min_x[s],
                max_x: max_x[s],
                min_z: min_z[s],
                max_z: max_z[s],
                first_index: cursor,
                index_count: idx_count,
            });
            cursor += idx_count;
        }
        if repeated {
            self.deck_faces
                .resize(quads * 2, bytemuck::Zeroable::zeroed());
            let (canonical, sectors) = self.deck_faces.split_at_mut(quads);
            let mut positions = write_pos.map(|index| index / 6);
            for (&face, &sector) in canonical.iter().zip(&self.quad_tile) {
                let dst = &mut positions[sector as usize];
                sectors[*dst] = face;
                *dst += 1;
            }
            if self.deck_faces.capacity() > (quads * 3).max(4096) {
                self.deck_faces.shrink_to(quads * 2 + quads / 2);
            }
            return;
        }
        self.tile_indices.resize(quads * 6, 0);
        for (q, &sector) in self.quad_tile.iter().enumerate() {
            let s = sector as usize;
            let dst = write_pos[s];
            let b = (q as u32) * 4;
            self.tile_indices[dst..dst + 6].copy_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
            write_pos[s] = dst + 6;
        }
        let needed = quads * 6;
        if self.tile_indices.capacity() > (needed + needed / 2).max(6144) {
            self.tile_indices.shrink_to(needed + needed / 4);
        }
    }

    pub fn prepare(&mut self, input: &Input<'_>) -> (bool, Uniform) {
        self.prepare_decks(input, None)
    }

    pub fn prepare_decks(
        &mut self,
        input: &Input<'_>,
        order: Option<DeckOrder>,
    ) -> (bool, Uniform) {
        let (mut key, mut uniform) = input.state();
        if let Some(order) = order
            && !key.fast
        {
            key.repeat(&mut uniform, order);
        }
        if self.key.as_ref() == Some(&key) {
            return (false, uniform);
        }
        if self.mask.as_ref().is_none_or(|m| !m.matches(input.texture)) {
            self.mask = Some(CloudMask::build(input.texture));
        }
        let mask = self.mask.as_ref().expect("cloud mask built");
        self.vertices.clear();
        self.deck_faces.clear();
        if key.deck.is_some() {
            self.vertices.shrink_to_fit();
            self.tile_indices.clear();
            self.tile_indices.shrink_to_fit();
        } else {
            self.deck_faces.shrink_to_fit();
        }
        if mask.filled_count == 0 {
            self.deck_faces.shrink_to_fit();
            self.vertices.shrink_to_fit();
            self.rebuild_tiles(&key);
            self.key = Some(key);
            return (true, uniform);
        }

        if self.cached_radius != Some(key.radius) {
            let r = key.radius.max(0);
            let approx =
                (std::f64::consts::PI * f64::from(r) * f64::from(r)) as usize + 4 * r as usize + 16;
            self.cells.clear();
            self.cells.reserve(approx);
            self.cells
                .extend(self::cells(key.radius).map(|(x, z)| (x as i16, z as i16)));
            if self.cells.capacity() > (self.cells.len() + self.cells.len() / 2).max(1024) {
                self.cells.shrink_to_fit();
            }
            self.cached_radius = Some(key.radius);
        }

        // Pre-size on cold builds using the texture's actual cloud fill ratio so
        // `vertices` avoids repeated doubling reallocations and 2x capacity overshoot.
        if key.deck.is_none() && self.vertices.capacity() == 0 {
            let total = (mask.w as usize).saturating_mul(mask.h as usize).max(1);
            let est_filled =
                (self.cells.len() as u64 * u64::from(mask.filled_count) / total as u64) as usize;
            let verts_per_cell = if !input.fast && key.top && key.bottom {
                12
            } else {
                8
            };
            self.vertices
                .reserve((est_filled * verts_per_cell + est_filled * 2).max(256));
        }

        if key.deck.is_some() {
            let table = &*DECK_VIEWS;
            mask.emit(
                &key,
                &self.cells,
                &mut self.wrap_x,
                &mut self.wrap_z,
                &mut self.deck_faces,
                |out, dx, dz, bits| emit_deck_cell(table, out, dx, dz, bits),
            );
        } else if input.fast {
            mask.emit(
                &key,
                &self.cells,
                &mut self.wrap_x,
                &mut self.wrap_z,
                &mut self.vertices,
                |out, x, z, _| {
                    emit_flat_cell(out, f32::from(x) * 12.0, f32::from(z) * 12.0, input.uv);
                },
            );
        } else {
            let vert_mask = u8::from(key.bottom) | (u8::from(key.top) << 1);
            mask.emit(
                &key,
                &self.cells,
                &mut self.wrap_x,
                &mut self.wrap_z,
                &mut self.vertices,
                |out, x, z, bits| {
                    emit_fancy_cell(
                        out,
                        vert_mask,
                        bits,
                        [i32::from(x) - key.sub_x, i32::from(z) - key.sub_z],
                        [f32::from(x) * 12.0, f32::from(z) * 12.0],
                        input.uv,
                    );
                },
            );
        }

        if self.vertices.is_empty() {
            self.vertices.shrink_to_fit();
        } else {
            let len = self.vertices.len();
            // Release excess capacity if cloud distance shrank or growth overshot,
            // leaving 25% headroom so normal snap-to-snap density shifts don't reallocate.
            if self.vertices.capacity() > (len + len / 2).max(4096) {
                self.vertices.shrink_to(len + len / 4);
            }
        }

        self.rebuild_tiles(&key);
        self.key = Some(key);
        (true, uniform)
    }
}

#[cfg(test)]
mod tests;
