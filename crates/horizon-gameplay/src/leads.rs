//! Resolution of the holder written into an entity's saved leash.
use horizon_client::mobs::leash::{self, Holder, Pending};
use horizon_core::nbt::Tag;

/// Prefer the live holder and keep an unresolved holder intact across saves.
/// Look up a runtime id only when an attached entity needs its saved UUID.
pub fn saved_leash(
    holder: Option<Holder>,
    pending: Option<Pending>,
    leash_player: Option<[i32; 4]>,
    level_player_uuid: Option<[i32; 4]>,
    mob_uuid: impl FnOnce(u32) -> [i32; 4],
) -> Option<Tag> {
    let Some(holder) = holder else {
        return pending.map(Pending::to_nbt);
    };
    let uuid = match holder {
        Holder::Player => leash_player.or(level_player_uuid).or(Some([0, 0, 0, 1])),
        Holder::Mob(id) | Holder::Boat(id) => Some(mob_uuid(id)),
        Holder::Knot(_) => None,
    };
    leash::to_nbt(holder, uuid)
}
