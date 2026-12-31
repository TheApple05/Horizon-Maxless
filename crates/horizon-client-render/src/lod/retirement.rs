//! One cleanup worker for a sequence of continuous integrated altitude shifts.
//! GPU view ownership stays on the render thread. The next CPU sampler must
//! wait for the old one to release its reader, including outstanding jobs.
use super::Lod;
use std::{sync::mpsc, thread};

#[derive(Default)]
pub struct Retirement {
    worker: Option<Worker>,
}

struct Worker {
    pending: bool,
    jobs: mpsc::SyncSender<Cleanup>,
    released: mpsc::Receiver<()>,
    owner: thread::JoinHandle<()>,
}

type Cleanup = Box<dyn FnOnce() + Send>;

impl Worker {
    fn spawn() -> std::io::Result<Self> {
        let (jobs, take) = mpsc::sync_channel::<Cleanup>(1);
        let (done, released) = mpsc::sync_channel(1);
        let owner = thread::Builder::new()
            .name("Far terrain cleanup".into())
            .spawn(move || {
                horizon_threads::far_terrain_current();
                while let Ok(cleanup) = take.recv() {
                    cleanup();
                    if done.send(()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            pending: false,
            jobs,
            released,
            owner,
        })
    }
}

impl Retirement {
    pub fn pending(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.pending)
    }

    /// Post cache invalidation after the last sampler exits and before
    /// acknowledging the handoff. A late answer could repopulate a cache
    /// keyed only by column after the world moved to another height.
    pub fn start(&mut self, mut old: Lod, released: impl FnOnce() + Send + 'static) {
        if self.pending() {
            self.finish();
        }
        old.stop_workers();
        let cleanup: Cleanup = Box::new(move || {
            drop(old);
            released();
        });
        let worker = match &mut self.worker {
            Some(worker) => worker,
            None => match Worker::spawn() {
                Ok(worker) => self.worker.insert(worker),
                // No thread was created. Retire synchronously on failure.
                Err(error) => {
                    log::warn!("Could not defer far terrain cleanup: {error}");
                    cleanup();
                    return;
                }
            },
        };
        // No new sampler can have started until the previous acknowledgement.
        // The single slot must therefore be empty. Keep the ordering even
        // if the cleanup thread has gone away.
        match worker.jobs.try_send(cleanup) {
            Ok(()) => worker.pending = true,
            Err(mpsc::TrySendError::Full(run) | mpsc::TrySendError::Disconnected(run)) => {
                self.finish();
                run();
            }
        }
    }

    /// Poll only for completion of the drop, without joining an OS thread
    /// on the frame path. Consume the acknowledgement before admitting a job.
    pub fn ready(&mut self) -> bool {
        let Some(worker) = self.worker.as_mut().filter(|w| w.pending) else {
            return true;
        };
        match worker.released.try_recv() {
            Ok(()) => worker.pending = false,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => self.finish(),
        }
        true
    }

    /// Drain on a reset or world exit. Closing the sender wakes an idle
    /// worker, and queued work still releases its reader before we return.
    pub fn finish(&mut self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.jobs);
            if worker.owner.join().is_err() {
                log::warn!("Far terrain cleanup ended unexpectedly");
            }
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
        sync::{Arc, atomic::Ordering},
        time::Duration,
    };

    #[test]
    fn maxless_continuous_retirements_share_one_worker_and_release_every_reader() {
        let mut slot = Retirement::default();
        let mut owner = None;
        for _ in 0..12 {
            let old = Lod::scheduler_for_test();
            let shared = Arc::downgrade(&old.shared);
            slot.start(old, || {});
            let thread_id = slot.worker.as_ref().unwrap().owner.thread().id();
            assert_eq!(*owner.get_or_insert(thread_id), thread_id);
            let now = std::time::Instant::now();
            while !slot.ready() {
                assert!(now.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(1));
            }
            assert!(shared.upgrade().is_none());
            assert!(slot.ready());
        }
        slot.finish();
        assert!(slot.worker.is_none());
        assert!(!slot.pending());
    }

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
            let (posted, cleared) = mpsc::channel();
            let reader = shared.clone();
            slot.start(old, move || {
                posted.send(reader.upgrade().is_none()).unwrap()
            });
            assert!(shared.upgrade().unwrap().stop.load(Ordering::Relaxed));
            let mut admitted = Vec::new();
            for origin in (128..=12_800).step_by(128) {
                if slot.ready() {
                    admitted.push(origin);
                }
            }
            assert!(admitted.is_empty());
            assert!(slot.pending());
            assert_eq!(cleared.try_recv(), Err(mpsc::TryRecvError::Empty));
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
            assert_eq!(cleared.try_recv(), Ok(true));
            assert!(shared.upgrade().is_none());
        }
    }
}
