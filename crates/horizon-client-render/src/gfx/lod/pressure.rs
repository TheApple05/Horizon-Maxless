//! Opt-in regression for the real LOD uploader with deterministic arena pressure.
use super::{Bounds, DrawKey, Renderer, SectionMesh, Tile, TileKey};
use crate::{
    gfx::{
        arena::{Arena, GRAIN},
        output::{DisplayReading, FrameRequest},
        panorama,
    },
    graphics::{Graphics, GraphicsApi},
    mesher::TerrainVertex,
};
use std::{sync::Arc, time::Duration};
#[cfg(windows)]
use winit::platform::windows::EventLoopBuilderExtWindows;
#[cfg(target_os = "linux")]
use winit::platform::x11::EventLoopBuilderExtX11;
use winit::{event_loop::EventLoop, window::Window};

const KEY: TileKey = TileKey {
    x: -1,
    z: 2,
    level: 1,
};
const PEER: TileKey = TileKey { x: 3, ..KEY };

fn mesh(solid: usize, water: usize, marker: u32) -> SectionMesh {
    let height = marker as f32;
    let quad = [
        [0., height, 1.],
        [1., height, 1.],
        [1., height, 0.],
        [0., height, 0.],
    ]
    .map(|pos| TerrainVertex::tiled(pos, [pos[0], 1. - pos[2]], 0, marker, 0));
    let mut tile = SectionMesh {
        solid: quad.repeat(solid),
        translucent: quad.repeat(water),
        ..SectionMesh::default()
    };
    tile.bounds = tile.compute_bounds();
    tile
}

fn tile(renderer: &Renderer, key: DrawKey) -> &Tile {
    if key.dy == 0 {
        renderer.lods.get(&key.tile)
    } else {
        renderer.lods.vertical.get(&key)
    }
    .expect("LOD tile should still be resident")
}

fn read_tile(
    renderer: &mut Renderer,
    key: DrawKey,
    slot: u32,
    expected: &SectionMesh,
    drawn: bool,
) {
    if let Some(commands) = renderer.take_section_copies() {
        renderer.queue.submit([commands]);
    }
    let tile = tile(renderer, key);
    assert_eq!(tile.cull_slot, slot);
    let water = if drawn {
        tile.drawn_translucent()
            .map(|bounds| [bounds.min.y, bounds.max.y])
    } else {
        tile.translucent_y
    };
    let expected_y = expected.translucent.first().map(|v| [v.pos[1]; 2]);
    assert_eq!(water, expected_y);
    let (gpu, bounds) = if drawn {
        (tile.drawn(), tile.drawn_bounds())
    } else {
        (tile.mesh.as_ref(), tile.bounds)
    };
    assert_eq!(Some(bounds), Bounds::mesh(expected));
    assert_eq!(gpu.solid as usize, expected.solid.len() / 4);
    assert_eq!(gpu.translucent as usize, expected.translucent.len() / 4);
    let solid: &[u8] = if gpu.packed {
        assert!(!expected.packed.is_empty());
        bytemuck::cast_slice(&expected.packed)
    } else {
        bytemuck::cast_slice(&expected.solid)
    };
    for (arena, (page, start), expected_bytes) in [
        (&renderer.arena, (gpu.page, gpu.start), solid),
        (
            renderer
                .translucent_arena
                .as_ref()
                .unwrap_or(&renderer.arena),
            gpu.translucent_at,
            bytemuck::cast_slice(&expected.translucent),
        ),
    ] {
        if expected_bytes.is_empty() {
            continue;
        }
        let at = start * arena.stride();
        let data = arena
            .buffer(page)
            .slice(at..at + expected_bytes.len() as u64);
        let (sender, receiver) = std::sync::mpsc::channel();
        wgpu::util::DownloadBuffer::read_buffer(
            &renderer.device,
            &renderer.queue,
            &data,
            move |bytes| {
                sender
                    .send(bytes.expect("map geometry readback").to_vec())
                    .unwrap();
            },
        );
        renderer
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        assert!(
            receiver.recv().unwrap().as_slice() == expected_bytes,
            "changed GPU tile bytes for {key:?}"
        );
    }
}

fn renderer() -> (EventLoop<()>, Renderer) {
    let mut builder = EventLoop::builder();
    #[cfg(target_os = "linux")]
    builder.with_x11();
    let events = builder.with_any_thread(true).build().unwrap();
    #[allow(deprecated)]
    let window = Arc::new(
        events
            .create_window(
                Window::default_attributes()
                    .with_visible(false)
                    .with_inner_size(winit::dpi::PhysicalSize::new(32, 32)),
            )
            .unwrap(),
    );
    let (api, backend) = match std::env::var("WGPU_BACKEND").as_deref() {
        Ok("dx12") => (GraphicsApi::Dx12, wgpu::Backend::Dx12),
        Ok("vulkan") | Err(_) => (GraphicsApi::Vulkan, wgpu::Backend::Vulkan),
        Ok(other) => panic!("expected WGPU_BACKEND=vulkan or dx12, got {other}"),
    };
    let white = [255; 4];
    let settings = Graphics::default();
    let renderer = pollster::block_on(Renderer::new(
        window,
        true,
        &white,
        1,
        1,
        1,
        &[],
        &[],
        (&white, 1, 1),
        (&white, 1, 1),
        (&white, 1, 1),
        (&white, 1),
        Arc::new(panorama::Faces::colour([0; 4])),
        None,
        None,
        api,
        false,
        (false, false),
        &settings,
        FrameRequest::default(),
        DisplayReading::default(),
    ))
    .expect("open renderer with the requested graphics backend");
    let info = &renderer.info;
    assert_eq!(info.backend, backend);
    if let Ok(gpu) = std::env::var("HORIZON_LOD_TEST_GPU") {
        assert_eq!(info.device_type, wgpu::DeviceType::DiscreteGpu);
        assert!(
            info.name.contains(&gpu),
            "expected {gpu}, got {}",
            info.name
        );
    }
    println!(
        "LOD pressure device: {} ({:?}, {:?})",
        info.name, info.backend, info.device_type
    );
    (events, renderer)
}

fn tiny_arenas(renderer: &mut Renderer, split: bool, vertex_capacity: u64, index_capacity: u64) {
    renderer.clear_lods();
    let stride = size_of::<TerrainVertex>() as u64;
    renderer.arena = Arena::new(&renderer.device, stride, vertex_capacity, true);
    renderer.translucent_arena =
        split.then(|| Arena::new(&renderer.device, stride, vertex_capacity, true));
    renderer.sorted_indices = Arena::indices(&renderer.device, index_capacity, true);
}

fn horizontal_pressure(renderer: &mut Renderer) {
    for (split, denied) in [(false, 0), (false, 2), (true, 0), (true, 1), (true, 2)] {
        tiny_arenas(renderer, split, GRAIN, GRAIN);
        renderer.queue_lods(vec![(KEY, mesh(2, 2, 7))], vec![], None);
        renderer.upload_lods(Duration::MAX);
        let slot = tile(renderer, KEY.into()).cull_slot;
        read_tile(renderer, KEY.into(), slot, &mesh(2, 2, 7), true);

        // Reusing old ranges still works when no arena can grow.
        renderer.arena.block_growth = true;
        renderer.sorted_indices.block_growth = true;
        if let Some(arena) = &mut renderer.translucent_arena {
            arena.block_growth = true;
        }
        renderer.queue_lods(vec![(KEY, mesh(7, 3, 9))], vec![], None);
        renderer.upload_lods(Duration::MAX);
        assert!(renderer.lod_pending.is_none());
        read_tile(renderer, KEY.into(), slot, &mesh(7, 3, 9), true);

        // Each failing arena must keep the visible mesh and delay publication.
        renderer.arena.block_growth = denied == 0;
        renderer.sorted_indices.block_growth = denied == 2;
        if let Some(arena) = &mut renderer.translucent_arena {
            arena.block_growth = denied == 1;
        }
        let (solid, water) = if denied == 0 && split { (0, 1) } else { (1, 0) };
        let cutout = [(-2, 4)]
            .into_iter()
            .collect::<crate::fast_hash::FxHashSet<_>>();
        renderer.queue_lods(
            vec![(KEY, mesh(80, 80, 11)), (PEER, mesh(solid, water, 12))],
            vec![],
            Some(cutout.clone()),
        );
        renderer.upload_lods(Duration::MAX);
        assert!(
            renderer
                .lod_pending
                .as_ref()
                .is_some_and(|pending| pending.meshes.contains_key(&KEY))
        );
        assert!(renderer.lod_cutout.is_empty());
        read_tile(renderer, KEY.into(), slot, &mesh(7, 3, 9), true);
        if split || denied != 0 {
            renderer.upload_lods(Duration::ZERO);
            let peer = tile(renderer, PEER.into());
            let peer_slot = peer.cull_slot;
            assert_ne!(slot, peer_slot);
            assert!(peer.shown.is_none() && renderer.lod_cutout.is_empty());
            read_tile(
                renderer,
                PEER.into(),
                peer_slot,
                &mesh(solid, water, 12),
                true,
            );
        }

        renderer.arena.block_growth = false;
        renderer.sorted_indices.block_growth = false;
        if let Some(arena) = &mut renderer.translucent_arena {
            arena.block_growth = false;
        }
        renderer.upload_lods(Duration::MAX);
        assert!(renderer.lod_pending.is_none());
        assert_eq!(renderer.lod_cutout, cutout);
        read_tile(renderer, KEY.into(), slot, &mesh(7, 3, 9), true);
        read_tile(renderer, KEY.into(), slot, &mesh(80, 80, 11), false);
        renderer.clear_lods();
        for arena in [&renderer.arena, &renderer.sorted_indices]
            .into_iter()
            .chain(&renderer.translucent_arena)
        {
            assert!(arena.page_buffers().all(|(page, _)| arena.used(page) == 0));
        }
        println!(
            "LOD pressure: queued replacement and cutout passed (split={split}, arena={denied})"
        );
    }
}

fn adjacent_range(renderer: &mut Renderer) {
    tiny_arenas(renderer, false, 2 * GRAIN, 2 * GRAIN);
    renderer.queue_lods(vec![(KEY, mesh(1, 1, 5))], vec![], None);
    renderer.upload_lods(Duration::MAX);
    let slot = tile(renderer, KEY.into()).cull_slot;
    renderer.arena.block_growth = true;
    renderer.sorted_indices.block_growth = true;
    renderer.queue_lods(vec![(KEY, mesh(17, 16, 6))], vec![], None);
    renderer.upload_lods(Duration::MAX);
    assert!(renderer.lod_pending.is_some());
    read_tile(renderer, KEY.into(), slot, &mesh(1, 1, 5), true);

    // A newer job replaces the failed request, using the adjoining free range.
    renderer.queue_lods(vec![(KEY, mesh(16, 16, 8))], vec![], None);
    renderer.upload_lods(Duration::MAX);
    assert!(renderer.lod_pending.is_none());
    read_tile(renderer, KEY.into(), slot, &mesh(16, 16, 8), true);

    renderer.arena.close(0);
    renderer.queue_lods(vec![(KEY, mesh(8, 8, 10))], vec![], None);
    renderer.upload_lods(Duration::MAX);
    assert!(renderer.lod_pending.is_some());
    read_tile(renderer, KEY.into(), slot, &mesh(16, 16, 8), true);
    renderer.arena.reopen();
    renderer.queue_lods(vec![], vec![KEY], None);
    renderer.upload_lods(Duration::MAX);
    assert!(renderer.lod_pending.is_none());
    assert!(tile(renderer, KEY.into()).dying.is_some());
    println!("LOD pressure: adjacent range, closing page and superseding requests passed");
}

fn vertical_pressure(renderer: &mut Renderer) {
    tiny_arenas(renderer, true, GRAIN, GRAIN);
    let draw = DrawKey::checked(KEY, 640).unwrap();
    assert!(renderer.try_upload_vertical_lod(KEY, draw.dy, &mesh(2, 2, 13)));
    let slot = tile(renderer, draw).cull_slot;
    renderer.arena.block_growth = true;
    renderer.translucent_arena.as_mut().unwrap().block_growth = true;
    renderer.sorted_indices.block_growth = true;
    assert!(!renderer.try_upload_vertical_lod(KEY, draw.dy, &mesh(80, 80, 14)));
    assert_eq!(renderer.vertical_lod_stats(), (1, 4));
    read_tile(renderer, draw, slot, &mesh(2, 2, 13), true);

    renderer.arena.block_growth = false;
    renderer.translucent_arena.as_mut().unwrap().block_growth = false;
    renderer.sorted_indices.block_growth = false;
    assert!(renderer.try_upload_vertical_lod(KEY, draw.dy, &mesh(80, 80, 15)));
    assert_eq!(renderer.vertical_lod_stats(), (1, 160));
    read_tile(renderer, draw, slot, &mesh(80, 80, 15), true);
    assert!(renderer.try_upload_vertical_lod(KEY, draw.dy, &SectionMesh::default()));
    assert_eq!(renderer.vertical_lod_stats(), (0, 0));
    println!("LOD pressure: translated donor bytes, culling slot, retry, and empty tile passed");
}

fn retained_pressure(renderer: &mut Renderer) {
    tiny_arenas(renderer, false, GRAIN, GRAIN);
    let packed = renderer.packed_quads;
    renderer.packed_quads = true;
    let expected = || {
        let mut tile = mesh(7, 0, 16);
        tile.packed = crate::lod::packed::layout(&tile.solid);
        assert!(!tile.packed.is_empty());
        tile.packed_far = true;
        tile
    };
    renderer.queue_lods(vec![(KEY, expected())], vec![], None);
    renderer.upload_lods(Duration::MAX);
    let old = tile(renderer, KEY.into());
    let slot = old.cull_slot;
    assert!(old.mesh.packed_far);
    read_tile(renderer, KEY.into(), slot, &expected(), true);

    renderer.shift_far_scene(16, (0, 0));
    renderer.arena.block_growth = true;
    renderer.queue_lods(vec![(KEY, mesh(80, 0, 17))], vec![], None);
    renderer.upload_lods(Duration::MAX);
    assert!(renderer.lod_pending.is_some());
    renderer.present_lods([0.; 3], true);
    let old = renderer.lods.retained.as_ref().expect("prior scene");
    assert_eq!(old.scene.get(&KEY).unwrap().cull_slot, slot);
    assert!(old.transition.is_none());

    renderer.arena.block_growth = false;
    renderer.upload_lods(Duration::MAX);
    assert!(renderer.lod_pending.is_none());
    renderer.present_lods([0.; 3], true);
    assert!(
        renderer
            .lods
            .retained
            .as_ref()
            .unwrap()
            .transition
            .is_some()
    );
    let incoming_slot = tile(renderer, KEY.into()).cull_slot;
    assert_ne!(slot, incoming_slot);
    read_tile(renderer, KEY.into(), incoming_slot, &mesh(80, 0, 17), true);
    renderer.clear_lods();
    renderer.packed_quads = packed;
    println!("LOD pressure: packed terrain and retained-scene fade gate passed");
}

#[test]
#[ignore = "requires an isolated display and Vulkan or DirectX 12"]
fn allocation_failure_holds_the_handoff() {
    let _gpu = crate::gfx::test_gpu::lock();
    let (_events, mut renderer) = renderer();
    horizontal_pressure(&mut renderer);
    adjacent_range(&mut renderer);
    vertical_pressure(&mut renderer);
    retained_pressure(&mut renderer);
}
