//! Confirm a pasted Maxless return without feeding any part of it to the chat
//! editor, completion providers or saved command history.

use super::*;
use horizon_client::maxless::return_preview;

/// This classification is only for refusing truncated teleport commands.
/// The exact recognizer subsequently sees the unmodified clipboard.
pub(super) fn teleport_input(text: &str) -> bool {
    let prefix = text.trim_start();
    let command = prefix.starts_with('/');
    let mut words = prefix.trim_start_matches('/').split_whitespace();
    let teleport = |word| {
        matches!(
            word,
            "tp" | "teleport" | "minecraft:tp" | "minecraft:teleport"
        )
    };
    match words.next() {
        Some("execute" | "minecraft:execute") => {
            (command || words.next() == Some("in")) && words.any(teleport)
        }
        Some(word) => teleport(word) && (command || words.next() == Some("@s")),
        None => false,
    }
}

/// Only a complete replacement can be staged. Pasting a fragment into an
/// existing command must never silently leave an executable, clipped prefix.
fn long_teleport_paste(field: &horizon_client::screen_draw::TextField, text: &str) -> bool {
    if field.value.len().saturating_add(text.len()) < 256 {
        return false;
    }
    let kept = if field.value == "/" && text.starts_with('/') {
        0
    } else {
        field.value.encode_utf16().count() - field.selected_text().encode_utf16().count()
    };
    // A slashless complete return pasted over the entire field also needs
    // its command slash. Never send that boundary case as ordinary chat.
    let slash = usize::from(kept == 0 && !text.starts_with('/'));
    if text.encode_utf16().take(257).count() + kept + slash <= 256 {
        return false;
    }
    // The edit box strips newlines and disallowed glyphs before clipping.
    // Recognize the prefix that would actually be executed, including edits
    // halfway through "/tp". Only the untouched clipboard can be accepted.
    let raw_prefix = &text[..text.floor_char_boundary(text.len().min(256))];
    if teleport_input(raw_prefix) {
        return true;
    }
    let start = field.cursor.min(field.highlight);
    let end = field.cursor.max(field.highlight);
    let resulting: String = field
        .value
        .chars()
        .take(start)
        .chain(
            text.chars()
                .filter(|&c| horizon_client::clipboard::is_allowed_chat_character(c)),
        )
        .chain(field.value.chars().skip(end))
        .take(256)
        .collect();
    teleport_input(&resulting)
}

impl Game<'_> {
    pub(in crate::game) fn forget_return_paste(&mut self) {
        if let Some(remote) = &mut self.remote {
            remote.maxless_seen = false;
        }
        if let Some(screen) = &mut self.ui.chat_screen {
            screen.discard_staged_paste();
        }
    }
    pub(in crate::game) fn paste_chat_clipboard(&mut self) {
        let text = self.clipboard.text();
        if !self.try_return_paste(&text) {
            let m = Measure(&self.gui.atlas.font);
            let c = Commands {
                dispatcher: chat_tree(&self.remote),
                registries: &self.ui.registries,
            };
            if let Some(screen) = self.ui.chat_screen.as_mut() {
                screen.paste_text(&m, &c, &text);
            }
        }
    }

    fn can_return_here(&self, command: &str) -> bool {
        let (maxless, overworld) = match &self.remote {
            Some(remote) => (
                remote.has_level() && remote.maxless_seen,
                remote.maxless_origin.is_some() && remote.level == "minecraft:overworld",
            ),
            None => (
                self.player.is_some() && self.level.maxless.is_some(),
                self.maxless_frame(self.dim).is_some(),
            ),
        };
        maxless && (overworld || command.trim_start_matches('/').starts_with("execute "))
    }

    /// True when a long clipboard operation was handled, even when rejected.
    /// Falling through to the EditBox in that case can teleport to a different Z.
    pub(in crate::game) fn try_return_paste(&mut self, text: &str) -> bool {
        if self.pvp.chat_search {
            return false;
        }
        let Some(screen) = self.ui.chat_screen.as_ref() else {
            return false;
        };
        if !long_teleport_paste(&screen.input, text) {
            return false;
        }
        let field = &screen.input;
        let replaces =
            field.value.is_empty() || field.value == "/" || field.selected_text() == field.value;
        let (preview, command) = if !replaces {
            (
                horizon_client::lang::get("horizon.maxless.paste.select_all"),
                None,
            )
        } else if let Some(preview) = return_preview(text) {
            if self.can_return_here(text) && self.chat_abilities().send_commands {
                let command = if text.starts_with('/') {
                    text.to_owned()
                } else {
                    format!("/{text}")
                };
                (preview, Some(command))
            } else {
                (
                    horizon_client::lang::get("horizon.maxless.paste.unavailable"),
                    None,
                )
            }
        } else {
            (
                horizon_client::lang::get("horizon.maxless.paste.incomplete"),
                None,
            )
        };
        let m = Measure(&self.gui.atlas.font);
        self.ui
            .chat_screen
            .as_mut()
            .unwrap()
            .stage_command_paste(&m, preview, command);
        true
    }

    pub(super) fn dispatch_return_paste(&mut self, command: &str) {
        // Recheck the actual dimension and chat abilities at Enter. The screen
        // has already taken this immutable command, so repeated keys cannot reuse it.
        if self.chat_abilities().send_commands
            && self.can_return_here(command)
            && command.starts_with('/')
            && return_preview(command).is_some()
        {
            self.dispatch_chat_input(command);
        } else {
            self.system_message_local(Text::translate("horizon.maxless.paste.unavailable", &[]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::screen_draw::TextField;

    #[test]
    fn a_clipped_return_can_still_execute_at_a_different_z() {
        let command = format!(
            "/execute in minecraft:overworld run tp @s 0.50 {}.12500 12345.50 90.00 -30.00",
            "9".repeat(200)
        );
        assert_eq!(command.len(), 275);
        let (prefix, clipped) = normalize_chat_submission(&command);
        assert!(clipped && prefix.ends_with(".12500 12") && teleport_input(&prefix));
        assert!(long_teleport_paste(
            &TextField::new(0, 0, 200, 12),
            &command
        ));
        let compressed = format!("/tp {}@s 0 70 0", " ".repeat(275));
        assert!(!normalize_chat_submission(&compressed).1);
        let (prefix, clipped) = normalize_chat_submission(&format!("/say {}", "9".repeat(275)));
        assert!(clipped && !teleport_input(&prefix));
    }

    #[test]
    fn a_partial_or_filtered_long_paste_cannot_create_a_truncated_teleport() {
        let mut field = TextField::new(0, 0, 200, 12);
        field.value = "/t".into();
        field.cursor = 2;
        field.highlight = 2;
        let tail = format!("p @s 0 {} 12345.50 90.00 -30.00", "1".repeat(250));
        assert!(long_teleport_paste(&field, &tail));
        let field = TextField::new(0, 0, 200, 12);
        assert!(long_teleport_paste(&field, &format!("/t§{tail}")));
        assert!(!long_teleport_paste(
            &field,
            &format!("tp me when you can {}", "a".repeat(250))
        ));
        assert!(!long_teleport_paste(
            &field,
            &format!("ordinary {}", "😀".repeat(150))
        ));
    }
}
