use super::*;

#[test]
fn maxless_adjacent_views_exclude_exactly_the_live_sections_on_either_side() {
    let mut view = Window::new(Default::default()).unwrap();
    for sign in [-1, 1] {
        view.origin = ((BigInt::from(1) << 207usize) + 16i32) * sign;
        let opposite = -&view.origin;
        for dy in [-1280, -640, 640, 1280] {
            let band = &view.origin + dy;
            for low in (-656i32..=0).step_by(16) {
                for high in (0i32..=656).step_by(16) {
                    let (left, right) = (&band + low, &band + high);
                    let writers = [&opposite, &right, &view.origin, &left];
                    let visible = view.adjacent_visible(dy, writers.into_iter());
                    for y in (-192..448).step_by(16) {
                        let free = [low, high]
                            .into_iter()
                            .all(|d| !(d - 192..d + 448).contains(&y));
                        assert_eq!(visible.contains(&y), free, "dy={dy} {low} {high} {y}");
                    }
                }
            }
        }
    }
    view.origin = (BigInt::from(1u8) << (8 * ADDRESS_BYTES - 1)) - 448;
    assert!(view.adjacent_visible(640, std::iter::empty()).is_empty());
    assert_eq!(
        view.adjacent_visible(-640, std::iter::once(&view.origin)),
        -192..448
    );
}

#[test]
fn crossing_the_decimal_boundary_produces_a_reopenable_world_on_both_sides() {
    let limit = BigInt::from(10u8).pow(MAX_WIRE_DIGITS as u32);
    for (sign, feet, expected) in [(1, 224.125, 96.125), (-1, 31.75, 159.75)] {
        let mut world = Window::new(Default::default()).unwrap();
        world.origin = (&limit - 128i32) * sign;
        let previous = world.to_tag();
        assert!(matches!(previous.get("Origin"), Some(Tag::String(_))));
        let (next, local) = Window::from_tag(&previous).unwrap().recenter(feet).unwrap();
        assert_eq!(next, &limit * sign);
        assert_eq!(local, expected);
        world.origin = next.clone();
        world.spawn_origin = -next;
        let saved = world.to_tag();
        assert!(matches!(saved.get("Origin"), Some(Tag::ByteArray(_))));
        assert_eq!(Window::from_tag(&saved).unwrap(), world);
    }
}

#[test]
fn packed_origin_admission_leaves_the_entire_active_column_representable() {
    let limit = BigInt::from(1u8) << (8 * ADDRESS_BYTES - 1);
    for (origin, outside) in [
        (&limit - 448i32, &limit - 432i32),
        (-&limit + 192i32, -&limit + 176i32),
    ] {
        assert_eq!(decode_origin(&encode_y(&origin)).unwrap(), origin);
        for offset in [SHAPE.min_y, SHAPE.max_y() - 1] {
            let y = &origin + offset;
            assert_eq!(decode_y(&encode_y(&y)).unwrap(), y);
        }
        assert!(decode_origin(&encode_y(&outside)).is_err());
    }
    for bytes in [
        vec![],
        vec![0],
        vec![0; ADDRESS_BYTES + 1],
        vec![0xff; ADDRESS_BYTES],
    ] {
        assert!(decode_y(&Tag::ByteArray(bytes)).is_err());
    }
}

#[test]
fn last_writable_windows_accept_the_whole_interval_and_allow_turning_back() {
    let limit = BigInt::from(1_u8) << (8 * ADDRESS_BYTES - 1);
    let (first, last) = (-&limit + 192_i32, &limit - 448_i32);
    let mut frame = Window::new(Default::default()).unwrap();
    for end in [&first, &last] {
        frame.origin.clone_from(end);
        for y in [-192, -191, -1, 0, 31, 32, 96, 223, 224, 446, 447] {
            let absolute = end + y;
            let (origin, local) = frame.locate(&absolute).unwrap();
            check_frame(&origin).unwrap();
            assert_eq!(&origin + local, absolute);
            assert!(SHAPE.contains_y(local));
            assert_eq!(frame.clamped_y(f64::from(y)), None);
        }
        let direction = if end == &first { -1 } else { 1 };
        let outside = if direction < 0 { -193 } else { 448 };
        let idle = if direction < 0 { -191.5 } else { 447.75 };
        assert!(!frame.needs_shift(idle, true));
        assert!(frame.needs_shift(idle, false));
        assert!(frame.needs_shift(f64::from(outside), true));
        assert!(frame.locate(&(end + outside)).is_err());
        let staying = frame.clamped_y(f64::from(outside)).unwrap();
        assert!(covers(staying));
        let back = if direction < 0 { 224.5 } else { 31.5 };
        assert!(frame.needs_shift(back, true));
        let (other, pos) = frame.recenter(back).unwrap();
        assert_eq!(other, end - direction * STRIDE);
        assert_eq!(pos.fract(), 0.5);
        frame.origin = other;
        assert!(frame.needs_shift(idle, true));
        assert_eq!(frame.clamped_y(f64::from(outside)), None);
    }

    // At both ends an unconstrained optimizer would select origins
    // outside the payload. A legal cover still exists, including a pair
    // of players who must share the final positive window.
    let points = [
        (&last + 447, last.clone()),
        (&first - 192, first.clone()),
        (&last + 224, last.clone()),
        (&first - 32, first.clone()),
    ];
    let plan = placement::arrange_writable(&points).unwrap();
    assert_eq!(
        plan.origins,
        [&last, &first, &last, &first].map(Clone::clone)
    );
    let mut at_limits = [(&last, 447), (&first, -192), (&last, 224), (&first, -32)];
    assert!(placement::balanced_live(&mut at_limits, 2));
    assert!(!placement::balanced_live(&mut at_limits, 3));
    for y in [&last + 448, &first - 193] {
        assert!(placement::arrange_writable(&[(y, BigInt::ZERO)]).is_none());
    }
}

#[test]
fn maxless_solo_steps_match_the_full_planner_and_signed_local_translation() {
    let mut frame = Window::new(Settings::default()).unwrap();
    let high = BigInt::from(1u8) << (8 * ADDRESS_BYTES - 1);
    let (first, last) = storage_edges(&high).unwrap();
    let verify = |frame: &Window, local: i32| {
        let absolute = &frame.origin + local;
        let feet = f64::from(local) + 0.875;
        let preferred = frame
            .recenter(feet)
            .map_or_else(|| frame.origin.clone(), |p| p.0);
        let expected = placement::arrange_writable(&[(absolute, preferred)]).unwrap();
        let direct = frame.solo_step(local).unwrap();
        assert_eq!(direct.origins, expected.origins);
        assert_eq!(direct.local, expected.local);
        let delta = i32::try_from(&frame.origin - &direct.origins[0]).unwrap();
        assert_eq!(direct.local[0] - local, delta);
    };
    for origin in [
        BigInt::ZERO,
        (-16).into(),
        (BigInt::from(1u8) << 207usize) + 112,
    ] {
        frame.origin = origin;
        assert!(frame.solo_step(-193).is_none());
        assert!(frame.solo_step(448).is_none());
        for y in SHAPE.min_y..SHAPE.max_y() {
            verify(&frame, y);
        }
    }
    for origin in [first.clone(), first + 48, last - 32, last.clone()] {
        frame.origin = origin;
        for y in [-192, 31, 224, 447] {
            verify(&frame, y);
        }
    }
}

#[test]
fn maxless_tight_live_writers_require_the_full_winning_path() {
    let mut frame = Window::new(Settings::default()).unwrap();
    let base = -(BigInt::from(1u8) << 513usize);
    let origins = [&base - 640, base];
    let mut stayed = 0;
    let mut moved = 0;
    // Five players force the min clearance below 64. Change the phase,
    // the join order and the group split while keeping the feet in range.
    for first in (0..640).step_by(8) {
        for spacing in [127, 128, 129] {
            let mut live: Vec<_> = (0..5)
                .map(|i| {
                    let y = first + i * spacing;
                    (&origins[(y / 640) as usize], y % 640 + SHAPE.min_y)
                })
                .collect();
            live.rotate_left(first as usize % 5);
            let writers = live
                .iter()
                .map(|p| p.0)
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            let inputs: Vec<_> = live
                .iter()
                .map(|&(origin, y)| {
                    frame.origin.clone_from(origin);
                    let preferred = frame
                        .recenter(f64::from(y) + 0.5)
                        .map_or_else(|| origin.clone(), |p| p.0);
                    (origin + y, preferred)
                })
                .collect();
            let plan = placement::arrange_writable(&inputs).unwrap();
            let keep = plan.can_stay(live.iter().map(|p| p.1));
            let same = plan.origins.iter().eq(live.iter().map(|p| p.0));
            if !keep {
                stayed += usize::from(same);
                moved += usize::from(!same);
            }
            assert_eq!(
                placement::balanced_live(&mut live, writers),
                keep || same,
                "{first} {spacing}"
            );
        }
    }
    assert!(stayed > 0 && moved > 0);
}

#[test]
fn weather_is_invariant_under_every_section_phase_at_both_integer_edges() {
    let mut before = crate::world::World::new(horizon_world::registry::BlockStateId(0), 0);
    let mut after = crate::world::World::new(horizon_world::registry::BlockStateId(0), 0);
    for base in [
        BigInt::ZERO,
        256.into(),
        (-256).into(),
        BigInt::from(1) << 31usize,
        -(BigInt::from(1) << 31usize),
        BigInt::from(1) << 207usize,
        -(BigInt::from(1) << 207usize),
    ] {
        for spacing in [128, 129, 256, 513, 4096] {
            let a = climate(&base, spacing);
            before.vertical_climate = Some(a);
            for dy in (-256_i32..=256).step_by(16) {
                let b = climate(&(&base + dy), spacing);
                after.vertical_climate = Some(b);
                let lo = SHAPE.min_y + dy.max(0);
                let hi = SHAPE.max_y() + dy.min(0);
                for y in lo..hi {
                    assert_eq!(before.weather_y(y), after.weather_y(y - dy));
                    // Compare intersections. The two frames need not
                    // contain identical portions of the end bands.
                    let old = a.bands.at(y).map(|s| s.start.max(lo)..s.end.min(hi));
                    let new = b
                        .bands
                        .at(y - dy)
                        .map(|s| (s.start + dy).max(lo)..(s.end + dy).min(hi));
                    assert_eq!(old, new);
                }
            }
        }
    }
    for spacing in 128..=4096 {
        let distant = (BigInt::from(1) << 207usize) * spacing;
        after.vertical_climate = Some(climate(&distant, spacing));
        // Each sky island near its nominal elevation has the same snow
        // line as the corresponding biome in the first archipelago.
        for y in [193, 230, 270] {
            assert_eq!(after.weather_y(y), y);
        }
        let plane = 230 + spacing as i32 / 2;
        assert_eq!(after.weather_y(plane), plane);
        assert_eq!(after.weather_y(plane + 1), plane + 1 - spacing as i32);
    }
    let deep = climate(&-(BigInt::from(1) << 120usize), 512);
    assert!(deep.bands.at(190).is_none());
    assert!(deep.healing_cloud_height(193.0, 192.0) > 448.0);
}

#[test]
fn a_roof_in_another_sky_cannot_stop_rain_here() {
    let first = climate(&BigInt::ZERO, 256).bands.sheltered();
    assert_eq!(first.at(193), Some(-192..359));
    assert_eq!(first.at(358), Some(-192..359));
    assert!(first.at(359).is_none());
    let one = climate(&BigInt::ZERO, 4096).bands;
    assert_eq!(one.at(193), Some(-192..448));
    assert!(one.sheltered().at(193).is_none());
}

#[test]
fn maxless_clouds_stay_at_the_pack_height_through_climbs_and_descents() {
    for spacing in [128, 256, 513, 4096] {
        let layer = |origin: i32| climate(&origin.into(), spacing).cloud_height(192.25);
        // The same camera at Y 160 before and after a 128-block shift.
        assert_eq!(layer(0) - 160.0, 32.25);
        assert_eq!(layer(128) - 32.0, 32.25);
        // At Y 416 and Y 672 the old projection put a fresh deck overhead.
        for origin in [256, 512, 499712] {
            assert!(!crate::clouds::in_vertical_range(
                layer(origin),
                160.0,
                128.0
            ));
        }
        assert_eq!(climate(&(-128).into(), spacing).cloud_height(120.5), 248.5);
    }
    let far = BigInt::from(1) << 207usize;
    for origin in [-&far, far] {
        let bottom = climate(&origin, 512).cloud_height(192.25);
        assert!(bottom.is_finite());
        assert!(!crate::clouds::in_vertical_range(bottom, 192.25, 2048.0));
    }
}

#[test]
fn clouds_and_cave_fog_ignore_the_choice_of_origin() {
    for base in [BigInt::from(0), BigInt::from(1) << 207usize] {
        for y in -64..448 {
            let local = f64::from(y) + 0.25;
            let a = climate(&base, 256).healing_cloud_height(local, 192.25);
            for shift in (-256..=256).step_by(16) {
                let dy = f64::from(shift);
                let b = climate(&(&base + shift), 256).healing_cloud_height(local - dy, 192.25);
                assert_eq!(a, b + dy as f32);
            }
        }
    }
    // A descent past local Y 32 can still be far above the global horizon.
    let high = BigInt::from(1) << 207usize;
    for origin in [BigInt::from(128), high] {
        assert!(atmosphere_y(&origin, 31.75) > 63.0);
        assert!(atmosphere_y(&(origin - 128), 159.75) > 63.0);
    }
    assert!(atmosphere_y(&(-128).into(), 190.75) < 63.0);
    assert_eq!(sky_visibility(&(-256).into(), 192.0), 0.5);
    assert_eq!(sky_visibility(&(-128).into(), 64.0), 0.5);
    assert_eq!(sky_visibility(&(BigInt::from(-1) << 207), 128.0), 0.0);
    assert_eq!(sky_visibility(&(BigInt::from(1) << 207), 128.0), 1.0);
}

#[test]
fn editable_layers_keep_the_bedrock_borders_immutable_at_any_origin() {
    let mut frame = Window::new(Settings::default()).unwrap();
    assert_eq!(frame.editable_layers(), None);
    let far = BigInt::from(1) << 207usize;
    frame.settings.floor = Some(-&far + 1i32);
    frame.settings.ceiling = Some(&far + 123i32);
    for origin in [
        -&far,
        -&far - 128i32,
        BigInt::from(0),
        far.clone(),
        &far + 128i32,
    ] {
        frame.origin = origin.clone();
        let editable = frame.editable_layers();
        for y in -192..448 {
            assert_eq!(
                editable.as_ref().is_none_or(|r| r.contains(&y)),
                frame.settings.contains(&(&origin + y)),
                "origin {origin}, y {y}",
            );
        }
    }
}

#[test]
fn exact_teleports_round_trip_without_global_floats() {
    let w = Window::new(Settings::default()).unwrap();
    for (input, floor, printed) in [
        ("-0.25", "-1", "-0.250"),
        ("-.5", "-1", "-0.500"),
        ("3.", "3", "3.000"),
        (".5", "0", "0.500"),
        ("-128", "-128", "-128.000"),
        (
            "-9223372036854775808.25",
            "-9223372036854775809",
            "-9223372036854775808.250",
        ),
        (
            "18446744073709551616.125",
            "18446744073709551616",
            "18446744073709551616.125",
        ),
        (
            "340282366920938463463374607431768211457",
            "340282366920938463463374607431768211457",
            "340282366920938463463374607431768211457.000",
        ),
    ] {
        let (block, fraction) = split_y(input).unwrap();
        let (origin, offset) = w.locate(&block).unwrap();
        assert!((64..192).contains(&offset));
        assert_eq!(read_origin(&origin.to_string()).unwrap(), origin);
        let local = f64::from(offset) + fraction;
        assert_eq!(global_y(&origin, local, 0), floor);
        assert_eq!(global_y(&origin, local, 3), printed);
    }
}

#[test]
fn copied_altitude_does_not_round_across_the_block_edge() {
    let world = Window::new(Settings::default()).unwrap();
    for (edge, expected) in [
        (448.0_f64, "447.999999999999"),
        (0.0, "-0.000000000001"),
        (-1.0, "-1.000000000001"),
    ] {
        assert_eq!(position_y(&BigInt::default(), edge.next_down()), expected);
    }
    for input in [
        "18446744073709551616.999999999999",
        "-18446744073709551616.000000000001",
        "-0.00000030125",
        "0.12500",
    ] {
        let (y, part) = split_y(input).unwrap();
        let (base, offset) = world.locate(&y).unwrap();
        let text = position_y(&base, f64::from(offset) + part);
        assert_eq!(text, input);
    }
}

#[test]
fn maxless_rebase_preserves_the_foot_block_at_adjacent_floats() {
    let mut w = Window::new(Settings::default()).unwrap();
    for sign in [-1, 0, 1] {
        w.origin = BigInt::from(sign) << 32768usize;
        for face in [-128.0_f64, -1.0, 0.0, 1.0, 32.0, 224.0, 320.0] {
            for feet in [face.next_down(), face, face.next_up()] {
                let expected = &w.origin + feet.floor() as i32;
                let (next, local) = w.recenter(feet).unwrap_or_else(|| (w.origin.clone(), feet));
                let delta = i32::try_from(&w.origin - &next).unwrap();
                let shifted = translated_y(feet, delta);
                let restored = Window::from_tag(&w.with_origin(&next).to_tag()).unwrap();
                for actual in [local, shifted] {
                    assert_eq!(&restored.origin + actual.floor() as i32, expected);
                    assert_eq!(translated_y(actual, -delta).floor(), feet.floor());
                }
                let (base, resolved) = w.destination(None, feet, true, None).unwrap();
                assert_eq!(base + resolved.floor() as i32, expected);
            }
        }
    }
    assert_eq!(
        translated_y(32.0_f64.next_down(), 128),
        160.0_f64.next_down()
    );
    assert_eq!(translated_y(32.0, 128), 160.0);
    assert!(translated_y(f64::NAN, 128).is_nan());
}

#[test]
fn natural_motion_keeps_position_across_both_edges_and_reversals() {
    let mut w = Window::new(Settings::default()).unwrap();
    assert!(w.recenter(32.0).is_none());
    assert!(w.recenter(223.999).is_none());
    let (base, local) = w.recenter(224.375).unwrap();
    assert_eq!((base.clone(), local), (128.into(), 96.375));
    w.origin = base;
    assert!(w.recenter(local - 0.5).is_none());
    let (base, local) = w.recenter(31.75).unwrap();
    assert_eq!((base.clone(), local), (0.into(), 159.75));
    w.origin = base;
    assert_eq!(w.recenter(-0.25), Some(((-128).into(), 127.75)));
    let (base, local) = w.recenter(-481.25).unwrap();
    assert_eq!((base, local), ((-640).into(), 158.75));
}

#[test]
fn maxless_optional_bounds_keep_exact_offsets_across_magnitude_changes() {
    for bit in [0, 30, 31, 32, 33, 63, 64, 127, 128, 207, 32719usize] {
        for sign in [-1, 1] {
            let power = BigInt::from(sign) << bit;
            for origin in [&power - 16, power.clone(), &power + 16] {
                for delta in [i32::MIN, -192, -1, 0, 1, 447, i32::MAX] {
                    assert_eq!(
                        local_bound(&(&power + delta), &origin),
                        i32::try_from(&power + delta - &origin).ok()
                    );
                }
                for edge in [i32::MIN, -1, 0, 1, i32::MAX] {
                    assert_eq!(
                        local_bound(&edge.into(), &origin),
                        i32::try_from(BigInt::from(edge) - &origin).ok()
                    );
                }
            }
        }
    }
}

#[test]
fn settings_survive_save_and_malformed_coordinates_are_rejected() {
    let mut w = Window::new(Settings {
        floor: Some((-512).into()),
        ceiling: Some(1024.into()),
        spacing: 384,
        structures: false,
    })
    .unwrap();
    w.origin = (-128).into();
    assert_eq!(Window::from_tag(&w.to_tag()).unwrap(), w);
    for old in [0, GENERATOR_VERSION - 1, GENERATOR_VERSION + 1] {
        let mut incompatible = w.to_tag();
        if let Tag::Compound(fields) = &mut incompatible {
            fields.insert("Generator".into(), Tag::Int(old));
        }
        assert!(Window::from_tag(&incompatible).is_err());
    }
    assert!(w.locate(&(-512).into()).is_err());
    assert_eq!(w.clamped_y(-385.0), Some(-383.0));
    assert_eq!(w.clamped_y(1152.0), Some(1150.0));
    assert_eq!(w.clamped_y(0.0), None);
    let huge = BigInt::from(1) << 207usize;
    w.settings.ceiling = Some(&huge + 200i32);
    w.origin = huge;
    assert_eq!(w.clamped_y(200.0), Some(198.0));
    w.settings.ceiling = Some(1024.into());
    w.origin = (-128).into();
    assert!(w.locate(&1024.into()).is_err());
    assert!(w.locate(&(-511).into()).is_ok());
    assert!(w.locate(&1023.into()).is_ok());
    for bad in [
        "",
        "+",
        "--10",
        "1e9",
        "NaN",
        ".",
        "0.-1",
        "0.0000000000001",
        "1.2.3",
        "0_0",
    ] {
        assert!(split_y(bad).is_err(), "{bad}");
    }
    assert!(integer(&"1".repeat(INPUT_DIGITS + 1)).is_err());
    assert!(read_origin("-127").is_err());
    assert!(Window::from_tag(&Tag::Int(1)).is_err());
}
