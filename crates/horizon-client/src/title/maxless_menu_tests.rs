use super::*;
use crate::clipboard::{EditShortcut, MemoryClipboard};

const SIZE: (f32, f32) = (320., 180.);

fn local_form(f: &mut Fixture) {
    let mut form = f.title.new_world();
    let Mode::Create { options, .. } = &mut form else {
        unreachable!()
    };
    // Mirror the Maxless binary's registration without changing the global
    // OnceLock shared with the ordinary-world test suite.
    options.native_maxless_available = true;
    options.custom_preset = Some(crate::maxless::PRESET.to_owned());
    options.tab = 1;
    f.title.set_mode(form);
}

fn button(title: &Title, id: &str) -> Button {
    title
        .buttons(SIZE.0, SIZE.1)
        .into_iter()
        .find(|b| b.agent_id == Some(id))
        .unwrap()
}

fn click(title: &mut Title, id: &str) {
    let b = button(title, id);
    assert!(b.enabled, "{id}");
    title.click(b.x + b.w / 2., b.y + 10., SIZE);
}

fn replace_text(title: &mut Title, value: &str) {
    let mut clipboard = MemoryClipboard(value.into());
    title.field_shortcut(EditShortcut::SelectAll, &mut clipboard);
    title.field_shortcut(EditShortcut::Paste, &mut clipboard);
}

fn focus(title: &Title) -> Option<&'static str> {
    let Mode::CreateMaxless { draft, .. } = &title.mode else {
        panic!("editor")
    };
    draft.focused_id()
}

#[test]
fn exact_terrain_settings_commit_from_the_keyboard_and_keep_the_world_form() {
    let mut f = Fixture::new();
    local_form(&mut f);
    let Mode::Create {
        name,
        seed,
        options,
        ..
    } = &mut f.title.mode
    else {
        unreachable!()
    };
    *name = "Exact heights".into();
    *seed = "123".into();
    options.structures = false;
    click(&mut f.title, "customize");
    click(&mut f.title, "maxless-floor");
    click(&mut f.title, "maxless-edit");
    assert_eq!(focus(&f.title), Some("maxless-floor-input"));
    let floor = format!("-1{}", "0".repeat(48));
    replace_text(&mut f.title, &floor);
    f.title.tab_dir(false, SIZE);
    assert_eq!(focus(&f.title), Some("maxless-ceiling-input"));
    replace_text(&mut f.title, "1501");
    f.title.tab_dir(false, SIZE);
    assert_eq!(focus(&f.title), Some("maxless-spacing-input"));
    replace_text(&mut f.title, "435");
    f.title.tab_dir(true, SIZE);
    assert_eq!(focus(&f.title), Some("maxless-ceiling-input"));
    assert!(f.title.confirm_key_size(SIZE).1);
    let Action::Create {
        name,
        seed,
        options,
        ..
    } = f.title.create_action()
    else {
        panic!("world form")
    };
    assert_eq!(name, "Exact heights");
    assert_eq!(seed, Some(123));
    assert_eq!(options.tab, 1);
    assert!(!options.structures);
    assert_eq!(
        options.maxless.floor,
        Some(crate::maxless::integer(&floor).unwrap())
    );
    assert_eq!(options.maxless.ceiling, Some(1501.into()));
    assert_eq!(options.maxless.spacing, 435);
    let _ = fs::remove_dir_all(&f.root);
}

#[test]
fn invalid_or_oversized_terrain_input_never_commits_and_defaults_can_be_cancelled() {
    let mut f = Fixture::new();
    local_form(&mut f);
    click(&mut f.title, "maxless-floor");
    click(&mut f.title, "customize");
    click(&mut f.title, "maxless-edit");
    let huge = format!("-1{}", "1".repeat(crate::maxless::INPUT_DIGITS + 2));
    for bad in ["1", "-1.5", "-", &huge] {
        replace_text(&mut f.title, bad);
        assert!(!button(&f.title, "done").enabled);
        assert!(!f.title.confirm_key_size(SIZE).1);
    }
    click(&mut f.title, "defaults");
    assert!(button(&f.title, "done").enabled);
    f.title.escape();
    click(&mut f.title, "maxless-edit");
    let Mode::CreateMaxless { draft, .. } = &f.title.mode else {
        unreachable!()
    };
    assert_eq!(draft.values(), &["-64", "", "384"]);
    f.title.tab_dir(false, SIZE);
    replace_text(&mut f.title, "127");
    assert!(!button(&f.title, "done").enabled);
    replace_text(&mut f.title, "128");
    f.title.tab_dir(false, SIZE);
    for bad in ["", "127", "4097", "300.0"] {
        replace_text(&mut f.title, bad);
        assert!(!button(&f.title, "done").enabled);
    }
    click(&mut f.title, "defaults");
    click(&mut f.title, "done");
    let Mode::Create { options, .. } = &f.title.mode else {
        unreachable!()
    };
    assert_eq!(options.maxless, crate::maxless::Settings::default());
    let _ = fs::remove_dir_all(&f.root);
}

#[test]
fn maxless_presets_and_exact_editor_have_distinct_small_screen_targets() {
    let mut f = Fixture::new();
    local_form(&mut f);
    let controls = f.title.buttons(SIZE.0, SIZE.1);
    for (i, a) in controls.iter().enumerate() {
        assert!(a.x >= 0. && a.x + a.w <= SIZE.0 && a.y + 20. <= SIZE.1);
        for b in &controls[i + 1..] {
            assert!(
                a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + 20. <= b.y || b.y + 20. <= a.y,
                "{:?} covers {:?}",
                a.agent_id,
                b.agent_id
            );
        }
    }
    let cycle = button(&f.title, "customize");
    f.title
        .scroll_worlds(-1., (cycle.x + 2., cycle.y + 2.), SIZE);
    click(&mut f.title, "maxless-floor");
    click(&mut f.title, "maxless-ceiling");
    let Mode::Create { options, .. } = &f.title.mode else {
        unreachable!()
    };
    assert_eq!(options.maxless.spacing, 384);
    assert_eq!(options.maxless.floor, Some((-64).into()));
    assert_eq!(options.maxless.ceiling, Some(320.into()));
    let _ = fs::remove_dir_all(&f.root);
}

#[test]
fn realms_hides_the_native_generator_and_refuses_a_stale_maxless_selection() {
    let mut f = Fixture::new();
    local_form(&mut f);
    let request = crate::realms::CreateWorldRequest {
        server: crate::realms::client::RealmServer::default(),
        slot: 1,
        kind: crate::realms::ResetKind::Empty,
        creation: None,
    };
    f.title.set_mode_with_pending(
        f.title.mode.clone(),
        Some(PendingRealmsCreate::Install(request)),
    );
    let Mode::Create { options, .. } = &mut f.title.mode else {
        unreachable!()
    };
    assert!(
        !options
            .preset_order
            .iter()
            .any(|id| id == crate::maxless::PRESET)
    );
    assert_ne!(options.preset_id(), crate::maxless::PRESET);
    options.custom_preset = Some(crate::maxless::PRESET.into());
    assert!(matches!(f.title.create_or_upload(), Action::None));
    assert!(matches!(f.title.mode, Mode::Error { .. }));
    assert!(f.title.realms_create.is_some());
    assert_eq!(fs::read_dir(&f.title.saves).unwrap().count(), 0);
    let _ = fs::remove_dir_all(&f.root);
}
