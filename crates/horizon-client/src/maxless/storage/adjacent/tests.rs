use super::super::native_tests::{assets, resources};
use super::*;

fn owner(root: &Path, frame: &Window) -> Arc<save::SaveDir> {
    let db = Store::with_generator(root, frame.origin.clone(), empty_column).unwrap();
    Arc::new(save::SaveDir::with_backend(
        frame.auxiliary_dir(root),
        SHAPE,
        Arc::new(db),
    ))
}

fn sampler(save: &Arc<save::SaveDir>, frame: &Window, dy: i32) -> Box<dyn LodSampler> {
    clipped_sampler(save, frame, dy, -192..448)
}

fn clipped_sampler(
    save: &Arc<save::SaveDir>,
    frame: &Window,
    dy: i32,
    visible: Range<i32>,
) -> Box<dyn LodSampler> {
    let (origin, band) = save
        .maxless_store()
        .unwrap()
        .adjacent_pages(frame, 0, dy, visible)
        .unwrap();
    let (registry, biomes) = resources();
    Arc::new(Source {
        save: Arc::downgrade(save),
        band,
        terrain: Arc::new(Terrain::test_lod(0, &origin, &frame.settings)),
        assets: Arc::new(assets(registry)),
        biomes,
    })
    .sampler()
}

fn plate(levels: &[i32]) -> Chunk {
    let mut chunk = empty_column(-1, -1);
    for &y in levels {
        for i in 0..256 {
            chunk.set(i & 15, y, i >> 4, 1);
        }
    }
    chunk
}

fn write(root: &Path, origin: BigInt, levels: &[i32]) {
    let store = Store::with_generator(root, origin, empty_column).unwrap();
    let (registry, biomes) = resources();
    let context = || BackendContext {
        registry,
        biomes: &biomes,
        tables: None,
        shape: SHAPE,
    };
    store
        .write(
            "region",
            &[
                (
                    (-1, -1),
                    BackendRecord::Chunk(&plate(levels), context(), None),
                ),
                (
                    (-2, -1),
                    BackendRecord::Chunk(&empty_column(-2, -1), context(), None),
                ),
            ],
        )
        .unwrap();
}

fn ranges(column: &Column) -> Vec<(i16, i16)> {
    column.spans.iter().map(|s| (s.min, s.max)).collect()
}

fn check_tile(tile: &[Column]) {
    assert_eq!(tile.len(), 256);
    for column in tile {
        let mut last = -192;
        for s in &column.spans {
            assert!(last <= s.min && s.min < s.max && s.max <= 448);
            last = s.max;
        }
    }
}

#[test]
fn both_edges_of_all_four_deep_bands_survive_pending_and_committed_shared_pages() {
    let root = tempfile::tempdir().unwrap();
    create_test_store(root.path()).unwrap();
    // At phase 1 every adjacent pair shares one 128-block page.
    let frame = test_window(-(BigInt::from(1u8) << 612usize) + 16);
    let bands = [(-1280, -144), (-640, -80), (640, 136), (1280, 320)];
    for (dy, marker) in bands {
        write(root.path(), &frame.origin + dy, &[-192, marker, 447]);
    }
    let save = owner(root.path(), &frame);
    let store = save.maxless_store().unwrap();
    let (registry, biomes) = resources();
    let blocked = store.writer.lock().unwrap();
    save.save_later(&[Arc::new(plate(&[-192, 447]))], registry, &biomes)
        .unwrap();
    let check = |stride: i32| {
        for (dy, marker) in bands {
            let mut reader = sampler(&save, &frame, dy);
            let tile = reader.grid(-16 * stride, -16 * stride, stride, 16);
            check_tile(&tile);
            let marker = marker as i16;
            assert_eq!(
                ranges(&tile[255]),
                [(-192, -191), (marker, marker + 1), (447, 448)]
            );
            assert!(
                tile[255 - 16 / stride as usize].spans.is_empty(),
                "saved air"
            );
            assert!(!tile[0].spans.is_empty(), "unvisited rock");
        }
    };
    check(4);
    drop(blocked);
    save.flush_durable().unwrap();
    check(8);
    check(16);
    assert!(!frame.auxiliary_dir(root.path()).exists());
}

#[test]
fn maxless_clipped_bands_show_saved_air_and_only_readable_sections_on_shared_pages() {
    let root = tempfile::tempdir().unwrap();
    create_test_store(root.path()).unwrap();
    let frame = test_window(-(BigInt::from(1u8) << 612usize) + 16);
    for dy in [-640, 640] {
        write(
            root.path(),
            &frame.origin + dy,
            &[-192, -81, -80, 95, 96, 447],
        );
    }
    let save = owner(root.path(), &frame);
    let store = save.maxless_store().unwrap();
    // Include coverage and payload queries while both gameplay locks are held.
    let gameplay = store.reader.lock().unwrap();
    let writer = store.writer.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        threads.spawn(|| {
            for dy in [-640, 640] {
                let mut sampler = clipped_sampler(&save, &frame, dy, -80..96);
                let tile = sampler.grid(-256, -256, 16, 16);
                check_tile(&tile);
                assert_eq!(ranges(&tile[255]), [(-80, -79), (95, 96)]);
                assert!(tile[254].spans.is_empty(), "saved air");
                assert!(!tile[0].spans.is_empty(), "unvisited rock");
                assert!(
                    tile.iter()
                        .all(|column| column.spans.iter().all(|s| s.min >= -80 && s.max <= 96))
                );
            }
            tx.send(()).unwrap();
        });
        let completed = rx.recv_timeout(Duration::from_secs(10));
        drop(writer);
        drop(gameplay);
        completed.unwrap();
    });
}

#[test]
fn natural_overlap_and_mined_intervals_preserve_order_and_gaps() {
    use horizon_world::registry::BlockStateId;
    let material = |min, max, id| Span {
        min,
        max,
        state: BlockStateId(id),
        biome: 0,
        light: 240,
    };
    let mut rock = Column::default();
    rock.spans.push(material(-192, 160, 1));
    rock.spans.push(material(130, 150, 2));
    resolve_overlap(&mut rock);
    assert_eq!(ranges(&rock), [(-192, 130), (130, 150), (150, 160)]);
    assert_eq!(rock.spans[1].state, BlockStateId(2));
    let mut saved = Column::default();
    saved.push(material(-160, -159, 3));
    let mut present = [false; COUNT];
    present[1..4].fill(true);
    present[20] = true;
    let column = overlay(&rock, saved, &present);
    assert_eq!(
        ranges(&column),
        [
            (-192, -176),
            (-160, -159),
            (-128, 128),
            (144, 150),
            (150, 160)
        ]
    );
}

#[test]
fn shifted_writer_preserves_unsaved_sections_and_does_not_wrap_its_last_section() {
    let root = tempfile::tempdir().unwrap();
    create_test_store(root.path()).unwrap();
    let frame = test_window((-200_016).into());
    let save = owner(root.path(), &frame);
    let initial = sampler(&save, &frame, 640).grid(-256, -256, 16, 16);
    check_tile(&initial);
    // The old writer began 16 blocks above this band. The last plate
    // lies just beyond it. All saved air between the two plates is real.
    write(root.path(), &frame.origin + 656, &[-192, 431, 432]);
    let tile = sampler(&save, &frame, 640).grid(-256, -256, 16, 16);
    check_tile(&tile);
    let mut expected = ranges(&initial[255]);
    expected.retain(|(min, _)| *min < -176);
    for (_, end) in &mut expected {
        *end = (*end).min(-176);
    }
    expected.extend([(-176, -175), (447, 448)]);
    assert_eq!(ranges(&tile[255]), expected);
    assert_eq!(tile[0], initial[0]);
}

#[test]
fn unknown_prefixes_stay_absent_and_a_source_does_not_hold_its_writer_open() {
    let root = tempfile::tempdir().unwrap();
    create_test_store(root.path()).unwrap();
    // The second upper band is in the next, unvisited 65,536-block prefix.
    let frame = test_window((BigInt::from(1u8) << 384usize) - 1008);
    let save = owner(root.path(), &frame);
    let store = save.maxless_store().unwrap();
    let count = || {
        store
            .reader
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM prefixes", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(count(), 1);
    let (_, band) = store.adjacent_pages(&frame, 0, 1280, -192..448).unwrap();
    assert!(band.pages.iter().all(Option::is_none));
    let mut reader = sampler(&save, &frame, 1280);
    check_tile(&reader.grid(0, 0, 4, 16));
    check_tile(&reader.grid(0, 0, 2, 16));
    check_tile(&reader.grid(0, 0, 1, 16));
    assert!(reader.grid(0, 0, 0, 16).is_empty());
    assert!(reader.grid(1, 0, 16, 16).is_empty());
    assert!(reader.grid(0, 0, 16, usize::MAX).is_empty());
    assert_eq!(count(), 1);
    assert!(store.adjacent_pages(&frame, 42, 640, -192..448).is_err());
    assert!(store.adjacent_pages(&frame, 0, 128, -192..448).is_err());
    assert!(store.adjacent_pages(&frame, 0, 640, -191..448).is_err());
    assert!(store.adjacent_pages(&frame, 0, 640, -192..464).is_err());
    let other = test_window(&frame.origin + 16);
    assert!(store.adjacent_pages(&other, 0, 640, -192..448).is_err());
    drop(save);
    assert!(reader.grid(0, 0, 4, 16).is_empty());
}

#[test]
fn a_bad_sibling_page_cannot_be_hidden_by_procedural_fallback() {
    let root = tempfile::tempdir().unwrap();
    create_test_store(root.path()).unwrap();
    let frame = test_window(0.into());
    write(root.path(), 640.into(), &[300]);
    let save = owner(root.path(), &frame);
    let mut reader = sampler(&save, &frame, 640);
    let tile = reader.grid(-256, -256, 16, 16);
    assert_eq!(ranges(&tile[255]), [(300, 301)]);
    let store = save.maxless_store().unwrap();
    store
        .writer
        .lock()
        .unwrap()
        .execute(
            "UPDATE slabs SET payload=x'00' WHERE kind='region' AND x=-1 AND z=-1",
            [],
        )
        .unwrap();
    assert!(reader.grid(-256, -256, 16, 16).is_empty());
    // A speculative failure in an unowned band cannot retire the owner.
    save.check_storage().unwrap();
}
