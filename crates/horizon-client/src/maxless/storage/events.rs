//! A block event lives in the logical level until its chunk can tick.
//! Replacing a Maxless writer must not discard it or fire it early during
//! /tick freeze. Like the ordinary level queue, this is session state.
use super::{BOTTOM, COUNT, HEIGHT, Store, TOP, page};
use horizon_world::level::{BlockEventData, Ticks};
use std::collections::HashMap;

type Sections = [HashMap<BlockEventData, u128>; page::WIDTH];

#[derive(Default)]
pub struct BlockEvents {
    // The same injective physical keys as terrain, local to this save.
    // Only a row's intra-section Y remains in the event itself.
    pages: HashMap<Box<[u8]>, Sections>,
    sequence: u128,
}

impl BlockEvents {
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Called once at retirement, when the old queue no longer runs.
    pub fn park(&mut self, store: &Store, ticks: &mut Ticks) {
        while let Some(mut event) = ticks.pop_block_event() {
            if !(BOTTOM..TOP).contains(&event.pos.y) {
                continue;
            }
            let slot = store.phase + ((event.pos.y - BOTTOM) / HEIGHT) as usize;
            event.pos.y = event.pos.y.rem_euclid(HEIGHT);
            let key = store.keys[slot / page::WIDTH].stored();
            let sections = match self.pages.get_mut(key) {
                Some(found) => found,
                None => self.pages.entry(key.into()).or_default(),
            };
            // The same event can be queued again while a frozen level
            // crosses several writers. Keep its first insertion order.
            sections[slot % page::WIDTH]
                .entry(event)
                .or_insert(self.sequence);
            self.sequence += 1;
        }
    }

    /// Run only at the ordinary block-event phase. Newly queued events
    /// follow the earlier ones, using the level's own deduplication.
    pub fn resume(
        &mut self,
        store: &Store,
        ticks: &mut Ticks,
        mut eligible: impl FnMut(&BlockEventData) -> bool,
    ) {
        if self.pages.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        for page_no in 0..store.page_count() {
            let key = store.keys[page_no].stored();
            let Some(sections) = self.pages.get_mut(key) else {
                continue;
            };
            let first = store.first(page_no);
            for (slot, events) in sections.iter_mut().enumerate() {
                let local = first + slot as i32;
                if !(0..COUNT as i32).contains(&local) || events.is_empty() {
                    continue;
                }
                // Unticketed events keep their original order even if
                // the writer closes again before their chunk can tick.
                events.retain(|original, order| {
                    let mut event = *original;
                    event.pos.y += BOTTOM + local * HEIGHT;
                    if !eligible(&event) {
                        return true;
                    }
                    ready.push((*order, event));
                    false
                });
            }
            // Another writer can own the other end of a shared page.
            if sections.iter().all(HashMap::is_empty) {
                self.pages.remove(key);
            }
        }
        if self.pages.is_empty() {
            self.sequence = 0;
        }
        if ready.is_empty() {
            return;
        }
        ready.sort_unstable_by_key(|(order, _)| *order);
        let newer: Vec<_> = std::iter::from_fn(|| ticks.pop_block_event()).collect();
        for (_, event) in ready {
            ticks.queue_block_event(event);
        }
        for event in newer {
            ticks.queue_block_event(event);
        }
    }
}
