//! The command registries the game keeps in step with what the world's content and data
//! packs define, outside the one-time build in `chat.rs`.
use super::{Dim, Game};
use horizon_client::maxless::commands::projection;

impl Game<'_> {
    /// Updated on world entry, dimension change and each committed vertical shift.
    /// A pending marker still refers to the *next* teleport and must not affect
    /// the commands sent from the player's current view.
    pub(in crate::game) fn sync_maxless_command_y(&mut self) {
        let overworld =
            self.dim == Dim::Overworld || self.levels.maxless_windows.contains_key(&self.dim);
        self.ui.registries.vertical_coordinates = if self.is_logical_server() {
            let shape = self.level_shapes.overworld;
            self.maxless_frame(self.dim)
                .or(self.level.maxless.as_ref())
                .map(|window| projection(&window.origin, shape, overworld, Some(&window.settings)))
        } else {
            // Remote clients learn the active shape from the dimension registry.
            self.remote_y_origin()
                .map(|origin| projection(origin, self.world.shape, overworld, None))
        };
    }

    /// Active enchantment registry snapshot for command codecs and completions.
    /// Replace both ID views; keep the existing registry tags intact.
    pub(in crate::game) fn sync_enchantment_registries(&mut self) {
        let ids = self
            .active_enchantment_definitions()
            .list
            .iter()
            .map(|entry| entry.id.to_string())
            .collect();
        self.ui.registries.set_enchantment_ids(ids);
    }
}
