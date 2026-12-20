//! One background daylight reader per active projection. Queued work owns
//! immutable sections, never live worlds or a mutable simulation level.
use super::{IN_FLIGHT, Target};
use horizon_client::{
    Result,
    chunk::{Section, sky_frame::SkyFrame},
    save::SaveDir,
};
use horizon_world::registry::BlockRegistry;
use std::sync::{Arc, mpsc};

pub(super) struct Request {
    pub(super) target: Target,
    pub(super) before: Arc<SkyFrame>,
    pub(super) save: Arc<SaveDir>,
    pub(super) live: Vec<(i32, Arc<Section>)>,
    /// Rare raw-tag saves and erases have no native section snapshot. Only
    /// the worker waits for those writes, then its receiver queries SQLite.
    pub(super) wait: Vec<Arc<SaveDir>>,
}

pub(super) struct Reply {
    pub(super) target: Target,
    pub(super) before: Arc<SkyFrame>,
    pub(super) boundary: std::result::Result<Arc<SkyFrame>, String>,
}

pub(super) struct Worker {
    pub(super) requests: mpsc::SyncSender<Request>,
    pub(super) replies: mpsc::Receiver<Reply>,
}

impl Worker {
    pub(super) fn new(registry: &'static BlockRegistry) -> Result<Self> {
        let (requests, read) = mpsc::sync_channel::<Request>(IN_FLIGHT);
        let (write, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("maxless-skylight".into())
            .spawn(move || {
                while let Ok(req) = read.recv() {
                    let boundary = (|| -> Result<_> {
                        for save in req.wait {
                            save.flush_columns(&[req.target.1])?;
                            if save.failed_chunk_writes().contains(&req.target.1) {
                                return Err("cannot project rejected Maxless terrain record".into());
                            }
                        }
                        req.save
                            .maxless_store()
                            .ok_or("missing Maxless daylight reader")?
                            .project_sky(req.target.1, registry, req.live)
                    })()
                    .map_err(|e| e.to_string());
                    if write
                        .send(Reply {
                            target: req.target,
                            before: req.before,
                            boundary,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok(Self { requests, replies })
    }
}
