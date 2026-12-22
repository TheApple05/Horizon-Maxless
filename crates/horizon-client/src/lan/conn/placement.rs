//! A frame change cannot reach a player before its inventory and origin
//! are durable. Use the sender's existing ordered queue, including mod
//! payloads. A packet watch and a save can hold that queue independently.
use super::{LatePayload, LatePayloadBody, Ordering, PlayerSender, PoisonError};

const WATCH: u8 = 1;
const CHECKPOINT: u8 = 2;

/// Only the server tick starts a placement. Each sender belongs to at most
/// one guest. A save listener can disconnect a guest before commit.
pub struct CheckpointBatch(Vec<PlayerSender>);

impl CheckpointBatch {
    pub fn start<'a>(senders: impl Iterator<Item = &'a PlayerSender>) -> Self {
        let mut batch = Self(Vec::new());
        for sender in senders {
            // A network worker publishing a prepared reply must either
            // finish handing it over or see this checkpoint and queue it.
            let _late = sender.late.lock().unwrap_or_else(PoisonError::into_inner);
            if sender.staging.fetch_or(CHECKPOINT, Ordering::Relaxed) & CHECKPOINT == 0 {
                batch.0.push(sender.clone());
            }
        }
        batch
    }

    pub fn commit(mut self) {
        while let Some(sender) = self.0.pop() {
            sender.end_checkpoint(true);
        }
    }
}

impl Drop for CheckpointBatch {
    fn drop(&mut self) {
        for sender in &self.0 {
            sender.end_checkpoint(false);
        }
    }
}

impl PlayerSender {
    /// While either hold is active, even a mod payload must queue in order.
    pub fn staging(&self) -> bool {
        self.staging.load(Ordering::Relaxed) != 0
    }

    /// Mark a sender for the tick's mod packet ruling independently of a save.
    pub fn set_staging(&self, on: bool) {
        if on {
            self.staging.fetch_or(WATCH, Ordering::Relaxed);
        } else {
            self.staging.fetch_and(!WATCH, Ordering::Relaxed);
        }
    }

    pub(super) fn checkpoint_pending(&self) -> bool {
        self.staging.load(Ordering::Relaxed) & CHECKPOINT != 0
    }

    fn end_checkpoint(&self, saved: bool) {
        // Match payload publication's lock order. Do not reopen the queue
        // until every payload parked behind this placement has been handled.
        let mut late = self.late.lock().unwrap_or_else(PoisonError::into_inner);
        if !saved {
            self.discard_held(&mut late);
        } else if self.staging.load(Ordering::Relaxed) & WATCH == 0 {
            self.send_held(&mut late);
        }
        self.staging.fetch_and(!CHECKPOINT, Ordering::Relaxed);
    }

    pub(super) fn before_disconnect(&self) {
        let mut late = self.late.lock().unwrap_or_else(PoisonError::into_inner);
        if self.checkpoint_pending() {
            self.discard_held(&mut late);
        } else {
            self.send_held(&mut late);
        }
    }

    fn send_held(&self, late: &mut Vec<LatePayload>) {
        let held = std::mem::take(&mut *self.held());
        let taken = self.taken.swap(0, Ordering::Relaxed);
        self.deliver_in_order(held, std::mem::take(late), |at| at.saturating_sub(taken));
    }

    /// Terminal save failure or disconnect. Nothing in this batch may be
    /// released by a subsequent flush, including the shutdown kick.
    fn discard_held(&self, late: &mut Vec<LatePayload>) {
        for body in self.held().drain(..) {
            self.refund(&body);
        }
        for payload in late.drain(..) {
            let cost = match payload.body {
                LatePayloadBody::Single(_, cost) => cost,
                LatePayloadBody::Bundle(packets) => packets.iter().map(|(_, cost)| cost).sum(),
            };
            self.pending.fetch_sub(cost, Ordering::Relaxed);
        }
        self.taken.store(0, Ordering::Relaxed);
        self.set_staging(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lan::{Out, Ruling},
        raw_payloads::Transport,
    };
    use mod_api::PayloadId;

    #[test]
    fn maxless_checkpoint_keeps_the_watch_and_the_payload_order() {
        let (sender, queued) = PlayerSender::payload_executor_test_sender(Transport::empty());
        let batch = CheckpointBatch::start(std::iter::once(&sender));
        sender.send(vec![3]);
        let id = PayloadId("test:checkpoint".into());
        sender
            .prepare_payload(vec![77, 88], &id)
            .unwrap()
            .publish()
            .unwrap();
        sender.set_staging(true);
        sender.send(vec![4]);
        sender.flush();
        batch.commit();
        assert!(queued().is_empty());
        assert!(sender.staging());
        let bodies = sender.take_staged();
        sender.release_ruled(bodies.into_iter().map(|body| (body, Ruling::Keep)));
        let out = queued();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], [3]);
        assert!(out[1].ends_with(&[77, 88]));
        assert_eq!(out[2], [4]);
        assert!(!sender.staging());
    }

    #[test]
    fn maxless_worker_replies_keep_their_places_across_a_checkpoint() {
        let (sender, queued) = PlayerSender::payload_executor_test_sender(Transport::empty());
        let id = PayloadId("test:worker".into());
        let before = sender.prepare_payload(vec![71, 72], &id).unwrap();
        let during = sender
            .prepare_bundle(vec![(vec![73, 74], id.clone())])
            .unwrap();
        let after = sender.prepare_payload(vec![75, 76], &id).unwrap();

        std::thread::spawn(move || before.publish())
            .join()
            .unwrap()
            .unwrap();
        let batch = CheckpointBatch::start(std::iter::once(&sender));
        sender.send(vec![3]);
        std::thread::spawn(move || during.publish())
            .join()
            .unwrap()
            .unwrap();
        sender.send(vec![4]);
        assert_eq!(queued().len(), 1);
        batch.commit();
        std::thread::spawn(move || after.publish())
            .join()
            .unwrap()
            .unwrap();

        let out = queued();
        assert_eq!(out.len(), 7, "{out:?}");
        assert!(out[0].ends_with(&[71, 72]));
        assert_eq!(out[1], [3]);
        assert_eq!(out[2], out[4]); // Bundle delimiters.
        assert!(out[3].ends_with(&[73, 74]));
        assert_eq!(out[5], [4]);
        assert!(out[6].ends_with(&[75, 76]));
    }

    #[test]
    fn maxless_checkpoint_aborts_the_whole_batch_and_refunds_it() {
        let (sender, queued) = PlayerSender::payload_executor_test_sender(Transport::empty());
        let pending = || sender.pending.load(Ordering::Relaxed);
        let before = pending();
        let batch = CheckpointBatch::start(std::iter::once(&sender));
        sender.send_many([vec![3], vec![4]]);
        let id = PayloadId("test:checkpoint".into());
        sender
            .prepare_payload(vec![77], &id)
            .unwrap()
            .publish()
            .unwrap();
        sender
            .prepare_bundle(vec![(vec![88], id)])
            .unwrap()
            .publish()
            .unwrap();
        assert!(pending() > before);
        drop(batch);
        sender.flush();
        assert_eq!(pending(), before);
        assert!(queued().is_empty());
        assert!(!sender.staging());
    }

    #[test]
    fn a_disconnect_inside_a_maxless_save_discards_the_placement() {
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = PlayerSender::new(tx, Default::default());
        let batch = CheckpointBatch::start(std::iter::once(&sender));
        sender.send(vec![3]);
        sender.disconnect(horizon_core::nbt::Tag::String("closed".into()));
        batch.commit();
        assert!(matches!(rx.try_recv(), Ok(Out::Disconnect(_))));
        assert!(rx.try_recv().is_err());
        assert_eq!(sender.pending.load(Ordering::Relaxed), 0);
    }
}
