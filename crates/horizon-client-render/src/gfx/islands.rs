//! Distant natural terrain behind the editable window and the neighboring
//! meshes. The camera can turn through either pole without changing a single
//! sample. Only movement can expose new rows or strips of the clipmaps.
use super::{Frame, Renderer, arena, linear_blend, wgsl_prefix};
use crate::lod::IslandView;
use glam::Mat4;
use std::sync::{Arc, OnceLock, mpsc};
use wgpu::util::DeviceExt;

const WIDTH: u32 = 512;
const SLICES: u32 = 64;
const BYTES: u64 = (WIDTH * WIDTH * SLICES * 4) as u64;
const RECENTER: i32 = 128;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    rx: [f32; 4],
    ry: [f32; 4],
    rz: [f32; 4],
    eye: [f32; 4],
    base: [i32; 4],
    details: [f32; 4],
    fog_color: [f32; 4],
    fog: [f32; 4],
    center: [i32; 4],
    previous: [i32; 4],
    sky: [f32; 4],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Anchor([i32; 4]);

impl Anchor {
    fn for_eye(x: i32, z: i32, pivot: i32, old: Option<Self>) -> Self {
        let center = |value: i32, axis: usize| {
            if let Some(last) = old
                && last.0[axis].abs_diff(value) <= RECENTER as u32
            {
                return last.0[axis];
            }
            (value + RECENTER / 2).div_euclid(RECENTER) * RECENTER
        };
        Self([center(x, 0), center(z, 1), pivot, old.map_or(0, |a| a.0[3])])
    }

    /// Keep the physical slices where they are when the row table slides.
    /// Check all rows of the widest grid, including missing ones at sea
    /// level and the ceiling. The smaller grids use subsets of these rows.
    fn rebase(self, old: &IslandView, shift: i32, next: &IslandView) -> Option<Self> {
        if old.spacing != next.spacing || old.layers.is_empty() {
            return None;
        }
        let [x, z, pivot, phase] = self.0;
        let row = (pivot as usize).min(old.layers.len() - 1);
        let height = old.layers[row][2] as i32 - shift;
        let new_row = next.layers.partition_point(|r| (r[2] as i32) < height);
        let delta = new_row as i32 - row as i32;
        for i in pivot - 18..pivot + 18 {
            let was = old.layers.get(i as usize).copied().map(|mut layer| {
                layer[2] = (layer[2] as i32 - shift) as u32;
                layer
            });
            if was.as_ref() != next.layers.get((i + delta) as usize) {
                return None;
            }
        }
        // 180 is a multiple of all three slice counts (10, 18 and 36).
        Some(Self([x, z, pivot + delta, (phase - delta).rem_euclid(180)]))
    }
}

struct Pipelines {
    fill: wgpu::ComputePipeline,
    draw: wgpu::RenderPipeline,
}

impl Pipelines {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, linear: bool) -> Self {
        let label = Some("Maxless distant terrain");
        let source = wgsl_prefix::HDR_LIGHT.to_owned() + include_str!("islands.wgsl");
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label,
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let fill = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label,
            layout: None,
            module: &module,
            entry_point: Some("fill"),
            compilation_options: Default::default(),
            cache: None,
        });
        let draw = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label,
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            multisample: Default::default(),
            // Reversed Z. Only sky pixels survive. Nearby opaque terrain
            // always wins, and the pass cannot erase the world's depth.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Equal),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &linear_blend::frame_constants(format, linear),
                    ..Default::default()
                },
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { fill, draw }
    }
}

struct View {
    data: IslandView,
    chunks: u32,
    shift: i32,
    anchor: Option<Anchor>,
    atlas: wgpu::Buffer,
    params: wgpu::Buffer,
    fill: wgpu::BindGroup,
    draw: wgpu::BindGroup,
}

impl View {
    fn new(
        device: &wgpu::Device,
        pipes: &Pipelines,
        data: IslandView,
        chunks: u32,
        reuse: Option<wgpu::Buffer>,
    ) -> Option<Self> {
        let atlas = reuse.or_else(|| {
            arena::try_create(
                device,
                "Distant island columns",
                BYTES,
                wgpu::BufferUsages::STORAGE,
            )
        })?;
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Distant island camera"),
            size: size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layers = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Distant island rows"),
            contents: bytemuck::cast_slice(if data.layers.is_empty() {
                &[[0; 4]]
            } else {
                &data.layers
            }),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let bind = |layout: wgpu::BindGroupLayout, binding| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Distant island view"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: params.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: layers.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding,
                        resource: atlas.as_entire_binding(),
                    },
                ],
            })
        };
        let fill = bind(pipes.fill.get_bind_group_layout(0), 3);
        let draw = bind(pipes.draw.get_bind_group_layout(0), 2);
        Some(Self {
            data,
            chunks,
            shift: 0,
            anchor: None,
            atlas,
            params,
            fill,
            draw,
        })
    }
}

pub(super) struct Islands {
    format: wgpu::TextureFormat,
    linear: bool,
    pipes: Arc<OnceLock<Pipelines>>,
    view: Option<View>,
    pending: Option<(u32, mpsc::Receiver<Option<View>>)>,
    failed: bool,
}

impl Islands {
    pub(super) fn new(format: wgpu::TextureFormat, linear: bool) -> Self {
        Self {
            format,
            linear,
            pipes: Arc::default(),
            view: None,
            pending: None,
            failed: false,
        }
    }

    pub(super) fn shift(&mut self, delta: i32) {
        self.pending = None;
        if let Some(view) = &mut self.view {
            view.shift += delta;
        }
    }

    /// Return the actual sea row in the *current* coordinate system.
    /// A table still in flight, a shorter range, a missing row or the
    /// translucent fringe of islands.wgsl cannot stand in for terrain.
    pub(super) fn mainland(&self, range: f32, eye_y: f64) -> Option<i32> {
        let view = self.view.as_ref()?;
        let row = view.data.layers.first()?;
        let sea = (row[2] as i32).checked_sub(view.shift)?;
        let reach = f64::from(view.chunks) * 16.;
        let height = eye_y - f64::from(sea);
        // Even at the top of the 120-block trace interval the shader
        // must reach full opacity (1016). Also cover its bottom at nadir.
        (row[3] & (1 << 17) != 0
            && reach >= f64::from(range)
            && height >= 1016. + 120.
            && height + 120. <= reach)
            .then_some(sea)
    }

    pub(super) fn prepare(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame<'_>,
        view_proj: Mat4,
        fog_color: [f32; 4],
        fog: [f32; 4],
    ) -> Option<Anchor> {
        let view = self.view.as_ref()?;
        let data = &view.data;
        let eye = frame.camera;
        let y = (eye.y + f64::from(view.shift)) as f32;
        if y < data.zero as f32 || fog[1] < 800. || fog[3] < 800. {
            return None;
        }
        let x = eye.x.floor() as i32;
        let z = eye.z.floor() as i32;
        let pivot = data.layers.partition_point(|r| ((r[2] as i32) as f32) < y) as i32;
        let center = Anchor::for_eye(x, z, pivot, view.anchor);
        // Unproject the actual jittered image. No world-up cross product
        // or near-vertical special case at +90 or -90 degrees.
        let inverse = view_proj.inverse();
        if !inverse.is_finite() {
            return None;
        }
        let sky = frame.sky.sky_color;
        let params = Params {
            rx: inverse.x_axis.to_array(),
            ry: inverse.y_axis.to_array(),
            rz: inverse.w_axis.to_array(),
            eye: [
                (eye.x - f64::from(x)) as f32,
                y,
                (eye.z - f64::from(z)) as f32,
                (view.chunks * 16) as f32,
            ],
            base: [x, z, pivot, data.layers.len() as i32],
            details: [
                data.spacing as f32,
                data.zero as f32,
                data.ceiling as f32,
                frame.sky.sky_light_factor,
            ],
            fog_color,
            fog,
            center: center.0,
            previous: view.anchor.map_or([0, 0, -100, 0], |a| a.0),
            sky: [sky[0], sky[1], sky[2], 1.],
        };
        queue.write_buffer(&view.params, 0, bytemuck::bytes_of(&params));
        if view.anchor != Some(center) {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("Extend distant island grids"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipes.get()?.fill);
            pass.set_bind_group(0, &view.fill, &[]);
            pass.dispatch_workgroups(WIDTH / 8, WIDTH / 8, SLICES);
        }
        Some(center)
    }

    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let (Some(view), Some(pipes)) = (&self.view, self.pipes.get()) {
            pass.set_pipeline(&pipes.draw);
            pass.set_bind_group(0, &view.draw, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    // The renderer can abandon a frame after it has encoded a fill.
    // Publish its new bounds only once those commands have been submitted.
    pub(super) fn submitted(&mut self, at: Anchor) {
        if let Some(view) = &mut self.view {
            view.anchor = Some(at);
        }
    }
}

impl Renderer {
    pub fn clear_distant_islands(&mut self) {
        self.islands.pending = None;
        self.islands.view = None;
        self.islands.failed = false;
    }

    pub fn distant_islands(&self) -> Option<(usize, u32, i32)> {
        let view = self.islands.view.as_ref()?;
        view.anchor
            .map(|_| (view.data.layers.len(), view.chunks, view.shift))
    }

    /// Called only by the current private view. Its single vertical worker
    /// prepares both the high-precision address table and the lazy pipelines.
    /// A world reset drops the receiver, so a late result cannot be installed.
    pub(crate) fn prepare_distant_islands(
        &mut self,
        chunks: u32,
    ) -> Option<Box<dyn FnOnce(IslandView) + Send>> {
        let state = &mut self.islands;
        if state.failed || self.capture_copies.is_some() {
            return None;
        }
        if let Some((range, rx)) = &state.pending {
            match rx.try_recv() {
                Ok(Some(mut view)) if chunks == *range => {
                    if let Some(old) = &state.view
                        && let Some(anchor) = old.anchor
                    {
                        view.anchor = anchor.rebase(&old.data, old.shift, &view.data);
                    }
                    state.view = Some(view);
                }
                Ok(None) => {
                    log::warn!("Insufficient GPU memory for the distant island grids");
                    state.failed = true;
                }
                Err(mpsc::TryRecvError::Empty) => return None,
                _ => {}
            }
            state.pending = None;
        }
        // Preload another table well before its 2048-block overlap runs out.
        if state.failed
            || state
                .view
                .as_ref()
                .is_some_and(|v| v.chunks == chunks && v.shift.unsigned_abs() < 1536)
        {
            return None;
        }
        let limits = self.device.limits();
        if limits.max_storage_buffers_per_shader_stage < 2
            || u64::from(limits.max_storage_buffer_binding_size) < BYTES
            || limits.max_compute_invocations_per_workgroup < 64
        {
            state.failed = true;
            return None;
        }
        let reuse = state.view.as_ref().map(|v| v.atlas.clone());
        let pipes = state.pipes.clone();
        let format = state.format;
        let linear = state.linear;
        let device = self.device.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        state.pending = Some((chunks, rx));
        Some(Box::new(move |data| {
            let pipes = pipes.get_or_init(|| Pipelines::new(&device, format, linear));
            let _ = tx.try_send(View::new(&device, pipes, data, chunks, reuse));
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxless_ground_and_island_passes_validate_together() {
        let source = wgsl_prefix::HDR_LIGHT.to_owned() + include_str!("islands.wgsl");
        let module = naga::front::wgsl::parse_str(&source)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap();
    }

    #[test]
    fn maxless_camera_jitter_keeps_the_grid_but_travel_exposes_new_strips() {
        let start = Anchor::for_eye(8, -1, 23, None);
        for x in -128..=128 {
            let at = Anchor::for_eye(x, -x, 23, Some(start));
            assert_eq!(at, start);
        }
        let next = Anchor::for_eye(-129, 129, 22, Some(start));
        assert_eq!(next.0, [-128, 128, 22, 0]);
        let returned = Anchor::for_eye(8, -1, 23, Some(next));
        assert_eq!(returned, start);
    }

    #[test]
    fn maxless_sliding_the_row_table_keeps_existing_gpu_addresses() {
        let table = |start: i32| {
            IslandView::new(
                None,
                512,
                -100_000,
                i32::MAX,
                (start..start + 60).map(|i| ((i - start - 30) * 512, i as u64, false)),
            )
        };
        let first = table(0);
        let before = Anchor([128, -256, 33, 0]);
        for start in [-3, 3] {
            let mut moved = table(start);
            let next = before.rebase(&first, start * 512, &moved).unwrap();
            for count in [10, 18, 36] {
                for i in 33 - count / 2..33 + count / 2 {
                    assert_eq!((i - start + next.0[3]) % count, i % count);
                }
            }
            assert_eq!(next.rebase(&moved, -start * 512, &first), Some(before));
            // Even a single changed seed needs a new fill.
            moved.layers[32][1] ^= 1;
            assert_eq!(before.rebase(&first, start * 512, &moved), None);
        }
    }

    #[test]
    fn maxless_vertical_rays_keep_the_correct_hemisphere_with_jitter() {
        use glam::{Vec3, Vec4};
        for pitch in [-90., 90.] {
            let view = crate::camera::view_matrix(61., pitch);
            let jitter = Mat4::from_translation(Vec3::new(0.0005, -0.0005, 0.));
            let lens = super::super::world_projection(70., 1920. / 1017., 524288.);
            let inverse = (jitter * lens * view).inverse();
            for x in [-1., 0., 1.] {
                for y in [-1., 0., 1.] {
                    let ray = (inverse * Vec4::new(x, y, 0., 1.)).truncate().normalize();
                    assert!(ray.is_finite() && ray.y * pitch < 0.);
                    let clip = lens * view * (ray * 4096.).extend(1.);
                    let ndc = clip.truncate() / clip.w;
                    assert!((ndc.x + 0.0005 - x).abs() < 0.0001);
                    assert!((ndc.y - 0.0005 - y).abs() < 0.0001);
                }
            }
        }
    }
}
