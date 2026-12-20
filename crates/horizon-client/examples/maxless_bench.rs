//! Real-registry generation throughput and cross-window storage exerciser.
//! Use the same build, seed and column count for both sides of a comparison.
use horizon_assets::resource_source::ResourceRoot;
use horizon_client_lib::{
    Result,
    assets::Assets,
    biome::Biomes,
    blocks::BlockFacts,
    light::LightTables,
    maxless::{BigInt, Settings, Window, storage::Store, terrain::Terrain},
    save::{SaveDir, SaveTables},
};
use serde_json::json;
use std::{hint::black_box, path::PathBuf, sync::Arc, time::Instant};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let resources = PathBuf::from(args.next().ok_or("maxless_bench RESOURCES [COLUMNS]")?);
    let count = args
        .next()
        .map(|n| n.parse::<i32>())
        .transpose()?
        .unwrap_or(128);
    if !(1..=16384).contains(&count) {
        return Err("Choose 1 to 16384 columns".into());
    }
    let assets = Assets::load(&resources)?;
    let registry = assets.registry;
    let facts = BlockFacts::load(&resources, registry)?;
    let light = Arc::new(LightTables::load(&resources, registry, &facts)?);
    let biomes = Biomes::load(&ResourceRoot::directory(resources))?;
    let diamond = registry
        .default_state("minecraft:diamond_block")
        .ok_or("missing marker")?
        .0;
    let gold = registry
        .default_state("minecraft:gold_block")
        .ok_or("missing marker")?
        .0;
    let settings = Settings::default();
    let terrain =
        |origin: BigInt| Terrain::new(671233, origin, registry, &biomes, &settings).map(Arc::new);
    let root = tempfile::tempdir()?;
    let window = Window::new(settings.clone())?;
    Store::create(root.path(), 671233, &window)?;
    let tables = Arc::new(SaveTables::new(&assets));
    let open = |origin: BigInt| -> Result<SaveDir> {
        let mut frame = window.clone();
        frame.origin.clone_from(&origin);
        let store = Store::open(
            root.path(),
            671233,
            &frame,
            terrain(origin)?,
            light.clone(),
            assets.properties.clone(),
        )?;
        let save = SaveDir::with_backend(
            root.path().to_path_buf(),
            horizon_client_lib::maxless::SHAPE,
            Arc::new(store),
        );
        save.tables.get_or_init(|| Arc::clone(&tables));
        Ok(save)
    };
    let mut stats = Vec::new();
    // Include the first natural carry past command input and addresses near
    // both ends of the save decoder's budget. Leave room for the next frame.
    let carry = BigInt::from(10u8).pow(4096);
    let extreme =
        BigInt::from(10u8).pow(horizon_client_lib::maxless::MAX_WIRE_DIGITS as u32) - 512i32;
    let edge = BigInt::from(1u8) << (horizon_client_lib::maxless::ADDRESS_BYTES * 8 - 1);
    let origins = [
        BigInt::default(),
        (-4096).into(),
        4096.into(),
        -(BigInt::from(1) << 32usize),
        BigInt::from(1) << 32usize,
        -(BigInt::from(1) << 64usize),
        BigInt::from(1) << 64usize,
        -(BigInt::from(1) << 207usize),
        BigInt::from(1) << 207usize,
        -&carry,
        carry,
        -&extreme,
        extreme,
        // The first complete window and the last one that can move
        // upward by a whole stride. Both start on partial pages.
        -&edge + 192i32,
        edge - 576i32,
    ];
    for (i, origin) in origins.iter().enumerate() {
        let start = Instant::now();
        let generator = terrain(origin.clone())?;
        let setup_micros = start.elapsed().as_micros();
        black_box(generator.column(0, 0));
        let mut timings = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            for n in 0..count {
                black_box(generator.column((n % 16) - 8, n / 16 - 4));
            }
            timings.push(start.elapsed().as_secs_f64() * 1000.);
        }
        timings.sort_by(f64::total_cmp);
        let mut column = generator.column(-1, -2);
        let mut visible = 0;
        for s in &column.sections {
            visible += (0..4096).filter(|&k| s.get(k) != 0).count();
        }
        let start = Instant::now();
        let save = open(origin.clone())?;
        assert!(
            save.load(-1, -2, registry, &biomes).is_none(),
            "distinct address aliased"
        );
        column.set(4, 64, 7, diamond);
        column.set(1, 191, 3, if i % 2 == 0 { gold } else { 0 });
        let column = Arc::new(column);
        save.save(std::slice::from_ref(&column), registry, &biomes)?;
        save.flush_durable()?;
        drop(save);
        let write_ms = start.elapsed().as_secs_f64() * 1000.;
        let start = Instant::now();
        let next = open(origin + 128i32)?;
        let mut loaded = next
            .load(-1, -2, registry, &biomes)
            .ok_or("missing overlap")?;
        let read_ms = start.elapsed().as_secs_f64() * 1000.;
        for (old, new) in column.sections[8..].iter().zip(&loaded.sections) {
            assert!(
                (0..4096).all(|k| old.get(k) == new.get(k)),
                "reloaded blocks changed"
            );
            assert!(
                (0..64).all(|k| old.biomes.get(k) == new.biomes.get(k)),
                "reloaded biomes changed"
            );
        }
        let generated = terrain(origin + 128i32)?.column(-1, -2);
        let overlap = generated.sections.len() - 8;
        assert_eq!(generated.sections.len(), loaded.sections.len());
        for (expected, new) in generated.sections[overlap..]
            .iter()
            .zip(&loaded.sections[overlap..])
        {
            assert!(
                (0..4096).all(|k| expected.get(k) == new.get(k)),
                "new sections differ"
            );
        }
        loaded.set(4, -64, 7, gold);
        next.save(&[Arc::new(loaded)], registry, &biomes)?;
        next.flush_durable()?;
        drop(next);
        let back = open(origin.clone())?;
        assert_eq!(
            back.load(-1, -2, registry, &biomes).unwrap().get(4, 64, 7),
            gold
        );
        let row = json!({
            "origin": origin.to_string(),
            "setup_us": setup_micros,
            "generation_ms": timings,
            "columns_per_second": f64::from(count)*1000./timings[2],
            "sample_non_air": visible,
            "open_and_write_ms": write_ms,
            "open_and_overlap_read_ms": read_ms
        });
        eprintln!(
            "sample {i}: {}-bit address, {:.1} columns per second",
            origin.bits(),
            f64::from(count) * 1000. / timings[2]
        );
        stats.push(row);
    }
    let db = root.path().join("maxless/terrain.sqlite3");
    println!(
        "{}",
        json!({"columns": count, "results": stats, "db_bytes": db.metadata()?.len()})
    );
    Ok(())
}
