//! Exact Maxless settings are a draft until Done, like the other world editors.
use super::{Button, HudAtlas, HudBatch, Mode, Title, centered, lang, rgba};
use crate::{clipboard::FieldId, maxless, ui, widgets};
use std::cell::OnceCell;

pub(super) const OPEN: u8 = 34;
pub(super) const DONE: u8 = 94;
const CANCEL: u8 = 95;
const DEFAULTS: u8 = 96;

const FIELDS: [(&str, &str, &str); 3] = [
    (
        "maxless-floor-input",
        "horizon.maxless.floor",
        "horizon.maxless.editor.invalid_floor",
    ),
    (
        "maxless-ceiling-input",
        "horizon.maxless.ceiling",
        "horizon.maxless.editor.invalid_ceiling",
    ),
    (
        "maxless-spacing-input",
        "horizon.maxless.spacing",
        "horizon.maxless.editor.invalid_spacing",
    ),
];
// Keep an overflow character so an oversized paste cannot silently commit a
// different valid coordinate. The signed bounds allow one leading minus.
const TEXT_LIMIT: usize = maxless::INPUT_DIGITS + 2;

#[derive(Clone, Debug)]
pub struct MaxlessEditor {
    values: [String; 3],
    focus: Option<usize>,
    parsed: OnceCell<Result<maxless::Settings, usize>>,
}

impl MaxlessEditor {
    pub(super) fn new(settings: &maxless::Settings) -> Self {
        Self {
            values: [
                settings
                    .floor
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                settings
                    .ceiling
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                settings.spacing.to_string(),
            ],
            focus: Some(0),
            parsed: OnceCell::new(),
        }
    }

    pub fn values(&self) -> &[String; 3] {
        &self.values
    }

    pub fn focused_id(&self) -> Option<&'static str> {
        self.focus.map(|i| FIELDS[i].0)
    }

    pub fn invalid_id(&self) -> Option<&'static str> {
        self.settings().as_ref().err().map(|&i| FIELDS[i].0)
    }

    fn settings(&self) -> &Result<maxless::Settings, usize> {
        self.parsed.get_or_init(|| {
            let cap = |text: &str, field: usize| {
                if text.is_empty() {
                    Ok(None)
                } else {
                    maxless::integer(text).map(Some).map_err(|_| field)
                }
            };
            let mut result = maxless::Settings {
                floor: cap(&self.values[0], 0)?,
                ..Default::default()
            };
            result.validate().map_err(|_| 0usize)?;
            result.ceiling = cap(&self.values[1], 1)?;
            result.validate().map_err(|_| 1usize)?;
            let spacing = &self.values[2];
            if spacing.len() >= TEXT_LIMIT || !spacing.bytes().all(|ch| ch.is_ascii_digit()) {
                return Err(2);
            }
            result.spacing = spacing.parse().map_err(|_| 2usize)?;
            result.validate().map_err(|_| 2usize)?;
            Ok(result)
        })
    }

    pub(super) fn focused_field(&mut self) -> Option<(FieldId, &mut String, usize)> {
        let index = self.focus?;
        self.parsed.take();
        Some(((FIELDS[index].0, 0), &mut self.values[index], TEXT_LIMIT))
    }

    pub(super) fn blur(&mut self) {
        self.focus = None;
    }

    pub(super) fn focused_rect(&self, w: f32, h: f32) -> Option<[f32; 4]> {
        self.focus.map(|i| field_rect(w, h, i))
    }

    pub(super) fn tab(&mut self, reverse: bool, enabled: &[u8], button: &mut Option<u8>) {
        let fields = FIELDS.len();
        let count = fields + enabled.len();
        let current = self.focus.or_else(|| {
            enabled
                .iter()
                .position(|id| Some(*id) == *button)
                .map(|i| fields + i)
        });
        let next = match (current, reverse) {
            (Some(i), true) => (i + count - 1) % count,
            (Some(i), false) => (i + 1) % count,
            (None, true) => count - 1,
            (None, false) => 0,
        };
        self.focus = (next < fields).then_some(next);
        *button = next.checked_sub(fields).map(|i| enabled[i]);
    }

    pub(super) fn buttons(&self, w: f32, h: f32) -> Vec<Button> {
        let (left, width) = panel(w);
        let bw = ((width - 8.) / 3.).floor();
        [
            (
                DEFAULTS,
                "defaults",
                "horizon.maxless.editor.defaults",
                true,
            ),
            (DONE, "done", "gui.done", self.settings().is_ok()),
            (CANCEL, "cancel", "gui.cancel", true),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (id, agent_id, key, enabled))| Button {
            x: left + i as f32 * (bw + 4.),
            y: h - 27.,
            w: bw,
            label: lang::get(key),
            label_key: Some(key),
            enabled,
            id,
            agent_id: Some(agent_id),
            icon: None,
            trailing: None,
            action: match id {
                DONE => Some(widgets::Action::Done),
                CANCEL => Some(widgets::Action::Cancel),
                _ => None,
            },
        })
        .collect()
    }
}

fn panel(w: f32) -> (f32, f32) {
    let width = (w - 12.).clamp(1., 308.);
    (((w - width) * 0.5).floor(), width)
}

fn field_rect(w: f32, h: f32, i: usize) -> [f32; 4] {
    let (left, width) = panel(w);
    let label = (width * 0.36).floor();
    let top = (h / 2. - 50.).floor().clamp(24., 92.);
    [left + label, top + 24. * i as f32, width - label, 20.]
}

impl Title {
    pub(super) fn maxless_editor_click(
        &mut self,
        point: (f32, f32),
        (w, h): (f32, f32),
        hit: Option<u8>,
    ) {
        let Mode::CreateMaxless { draft, .. } = &mut self.mode else {
            return;
        };
        match hit {
            Some(DONE) => self.close_maxless_editor(true),
            Some(CANCEL) => self.close_maxless_editor(false),
            Some(DEFAULTS) => {
                *draft = MaxlessEditor::new(&maxless::Settings::default());
                draft.blur();
            }
            _ => {
                self.focused_button = None;
                draft.focus = (0..FIELDS.len()).find(|&i| {
                    let [x, y, fw, fh] = field_rect(w, h, i);
                    ui::hovered(point, x, y, fw, fh)
                });
            }
        }
    }

    pub(super) fn close_maxless_editor(&mut self, apply: bool) {
        let Mode::CreateMaxless { draft, parent } = &self.mode else {
            return;
        };
        let mut parent = (**parent).clone();
        if apply && let Mode::Create { options, .. } = &mut parent {
            let Ok(settings) = draft.settings() else {
                return;
            };
            options.maxless = maxless::Settings {
                structures: options.maxless.structures,
                ..settings.clone()
            };
        }
        self.set_mode(parent);
    }

    pub(super) fn draw_maxless_editor(
        &self,
        atlas: &HudAtlas,
        batch: &mut HudBatch,
        cursor: (f32, f32),
        draft: &MaxlessEditor,
        phases: &mut dyn FnMut(crate::screen_draw::RenderPhase, &mut HudBatch),
    ) {
        let (w, h) = (batch.width.ceil(), batch.height.ceil());
        ui::menu_background(batch, atlas, 0., 0., w, h, false);
        phases(crate::screen_draw::RenderPhase::Background, batch);
        let left = panel(w).0;
        let top = field_rect(w, h, 0)[1];
        centered(
            atlas,
            batch,
            &lang::get("horizon.maxless.editor.title"),
            (top - 32.).max(2.),
            u32::MAX,
        );
        if top >= 32. {
            centered(
                atlas,
                batch,
                &lang::get("horizon.maxless.editor.hint"),
                top - 16.,
                rgba(180, 180, 180, 255),
            );
        }
        let error = draft.settings().as_ref().err().copied();
        let message = error.map(|i| {
            let value = &draft.values[i];
            if i < 2 && value.trim_start_matches('-').len() > maxless::INPUT_DIGITS {
                lang::get("horizon.maxless.editor.too_long")
            } else {
                lang::get(FIELDS[i].2)
            }
        });
        for (i, &(id, key, _)) in FIELDS.iter().enumerate() {
            let rect @ [x, y, fw, fh] = field_rect(w, h, i);
            let label = lang::get(key);
            batch.text(atlas, &label, left, y + 6., u32::MAX, true);
            let focused = draft.focus == Some(i);
            let invalid = error == Some(i);
            let color = if invalid {
                rgba(255, 112, 112, 255)
            } else {
                rgba(224, 224, 224, 255)
            };
            self.caret.borrow_mut().draw_color_hovered(
                batch,
                atlas,
                ((id, 0), &draft.values[i], TEXT_LIMIT),
                rect,
                focused,
                self.started,
                color,
                ui::hovered(cursor, x, y, fw, fh),
            );
            widgets::name_last_edit_box(|| {
                if invalid && let Some(message) = &message {
                    widgets::join_for_narration(&[&label, message])
                } else {
                    label.clone()
                }
            });
            widgets::record_with_id(Some(id), &label, rect, true, widgets::Kind::Field);
            if i < 2 && draft.values[i].is_empty() && !focused {
                batch.text(
                    atlas,
                    &lang::get("horizon.maxless.unlimited"),
                    x + 4.,
                    y + 6.,
                    rgba(150, 150, 150, 255),
                    false,
                );
            }
        }
        if let Some(message) = message {
            centered(atlas, batch, &message, top + 72., rgba(255, 112, 112, 255));
        }
    }
}
