//! Raids are indexed by their village center. Two windows sharing a slab
//! see the same raid translated to local coordinates. A distant jump does not
//! bring a village battle along with it.
use super::{BOTTOM, Fragment, HEIGHT, Parts};
use crate::{Result, raid::Raids};
use horizon_core::nbt::{NamedTag, Tag};
use horizon_world::DATA_VERSION;

const KIND: &str = "raids";

fn decode(root: &NamedTag) -> Result<Raids> {
    if root.tag.get("DataVersion") != Some(&Tag::Int(DATA_VERSION)) {
        return Err("invalid Maxless raid version".into());
    }
    let data = root.tag.get("data").ok_or("missing raid data")?;
    let count = match data.get(KIND) {
        Some(Tag::List(values)) => values.len(),
        Some(_) => return Err("invalid Maxless raid list".into()),
        None => 0,
    };
    if !matches!(data.get("tick"), Some(Tag::Int(_)))
        || !matches!(data.get("next_id"), Some(Tag::Int(1..=2147483646)))
    {
        return Err("invalid Maxless raid counters".into());
    }
    let (result, _) = Raids::from_nbt_unseeded(data);
    if result.map.len() != count {
        return Err("invalid or duplicate Maxless raid".into());
    }
    Ok(result)
}

fn wrap(raids: Raids) -> NamedTag {
    NamedTag {
        name: "".into(),
        tag: Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            ("data", raids.to_nbt()),
        ]),
    }
}

pub(super) fn split(root: &NamedTag) -> Result<Parts<NamedTag>> {
    let mut raids = decode(root)?;
    let mut parts: Parts<NamedTag> = Default::default();
    for (index, part) in parts.iter_mut().enumerate() {
        let low = BOTTOM + index as i32 * HEIGHT;
        let here = raids.split_off(|_, raid| (low..low + HEIGHT).contains(&raid.center[1]));
        if !here.map.is_empty() {
            *part = Some(wrap(here));
        }
    }
    if !raids.map.is_empty() {
        return Err("raid center outside the active Maxless window".into());
    }
    Ok(parts)
}

pub(super) fn join(parts: Parts<Fragment>) -> Result<Option<NamedTag>> {
    let mut combined = Raids::default();
    for (index, part) in parts.into_iter().enumerate() {
        let Some(Fragment { source, root }) = part else {
            continue;
        };
        let mut group = decode(&root)?;
        let low = BOTTOM + source as i32 * HEIGHT;
        for raid in group.map.values_mut() {
            if !(low..low + HEIGHT).contains(&raid.center[1]) {
                return Err("Maxless raid in wrong slab".into());
            }
            raid.center[1] += (index as i32 - source as i32) * HEIGHT;
        }
        combined.tick = combined.tick.max(group.tick);
        if combined
            .next_id
            .max(group.next_id)
            .checked_add(i32::try_from(group.map.len())?)
            .is_none()
        {
            return Err("Maxless raid ID overflow".into());
        }
        combined.absorb(group);
    }
    Ok((!combined.map.is_empty()).then(|| wrap(combined)))
}

#[cfg(test)]
mod tests {
    use super::super::COUNT;
    use super::*;
    use crate::raid::Raid;

    #[test]
    fn promote_only_the_raids_in_the_shared_slabs() {
        let mut records = vec![];
        for (id, y) in [(2, -65), (3, -64), (4, 191), (5, 192), (6, 447)] {
            let mut data = Raid::new([1, y, -8], 2, 3).to_nbt();
            let Tag::Compound(fields) = &mut data else {
                panic!()
            };
            fields.insert("id".into(), Tag::Int(id));
            records.push(data);
        }
        let root = NamedTag {
            name: "".into(),
            tag: Tag::compound([
                ("DataVersion", Tag::Int(DATA_VERSION)),
                (
                    "data",
                    Tag::compound([
                        ("tick", Tag::Int(300)),
                        ("next_id", Tag::Int(6)),
                        ("raids", Tag::List(records)),
                    ]),
                ),
            ]),
        };
        let mut parts = split(&root).unwrap();
        let mut read: [Option<Fragment>; COUNT] = Default::default();
        for i in 1..COUNT {
            read[i - 1] = Some(Fragment {
                source: i,
                root: parts[i].take().unwrap(),
            });
        }
        let shifted = decode(&join(read).unwrap().unwrap()).unwrap();
        assert_eq!(shifted.tick, 300);
        assert_eq!(shifted.map.len(), 4);
        assert_eq!(shifted.map[&3].center, [1, -192, -8]);
        assert_eq!(shifted.map[&4].center, [1, 63, -8]);
        assert_eq!(shifted.map[&5].center, [1, 64, -8]);
        assert_eq!(shifted.map[&6].center, [1, 319, -8]);
    }
}
