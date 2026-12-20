//! Own the old worker tree through a continuous, private altitude shift.
//! Only CPU work moves here. The retained view stays on the render thread.
//! Another sampler cannot start before this slot has been drained.
use super::Lod;
use std::thread;

#[derive(Default)]
pub struct Retirement {
    owner: Option<thread::JoinHandle<()>>,
}

impl Retirement {
    pub fn pending(&self) -> bool {
        self.owner.is_some()
    }

    /// Stop both queues immediately. A worker in an existing read may
    /// still own its save until it returns. Never detach that owner.
    pub fn start(&mut self, mut old: Lod) {
        self.finish();
        old.stop_workers();
        let worker = thread::Builder::new()
            .name("Far terrain cleanup".into())
            .spawn(move || {
                horizon_threads::far_terrain_current();
                drop(old);
            });
        match worker {
            Ok(owner) => self.owner = Some(owner),
            // A failed spawn drops the closure and its Lod synchronously.
            Err(error) => log::warn!("Could not defer far terrain cleanup: {error}"),
        }
    }

    /// Probe while presenting. On world exit or an explicit reset use
    /// `finish` so no old reader can outlive the session.
    pub fn ready(&mut self) -> bool {
        if self.owner.as_ref().is_some_and(|h| !h.is_finished()) {
            return false;
        }
        self.finish();
        true
    }

    pub fn finish(&mut self) {
        if let Some(owner) = self.owner.take()
            && owner.join().is_err()
        {
            log::warn!("Far terrain cleanup ended unexpectedly");
        }
    }
}

impl Drop for Retirement {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, atomic::Ordering, mpsc},
        time::Duration,
    };

    #[test]
    fn maxless_one_retiring_owner_holds_the_reader_until_its_last_job_returns() {
        for shutdown in [false, true] {
            let mut old = Lod::scheduler_for_test();
            let shared = Arc::downgrade(&old.shared);
            let (release, blocked) = mpsc::channel();
            old.thread = Some(thread::spawn(move || {
                // A timeout turns an accidental synchronous join into a
                // test failure instead of leaving the test runner blocked.
                let _ = blocked.recv_timeout(Duration::from_secs(12));
            }));
            let mut slot = Retirement::default();
            assert!(slot.ready());
            slot.start(old);
            assert!(shared.upgrade().unwrap().stop.load(Ordering::Relaxed));
            let mut admitted = Vec::new();
            for origin in (128..=12_800).step_by(128) {
                if slot.ready() {
                    admitted.push(origin);
                }
            }
            assert!(admitted.is_empty());
            assert!(slot.pending());
            release.send(()).unwrap();
            if shutdown {
                drop(slot);
            } else {
                let now = std::time::Instant::now();
                while !slot.ready() {
                    assert!(now.elapsed() < Duration::from_secs(10));
                    thread::sleep(Duration::from_millis(1));
                }
                assert!(!slot.pending());
            }
            assert!(shared.upgrade().is_none());
        }
    }
}
