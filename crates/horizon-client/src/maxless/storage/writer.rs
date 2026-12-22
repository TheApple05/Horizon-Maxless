//! A WAL has a single writer. A neighboring window's durable flush can
//! outlast SQLite's busy timeout on a slow drive. Queue our own writers
//! before they enter SQLite, leaving its timeout for outside contention.
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, LockResult, Mutex, MutexGuard, PoisonError, Weak},
};

pub(super) fn busy(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
}

/// Only repeat an unsuccessful BEGIN. Each attempt has the connection's
/// five-second busy handler. No page read, edit or commit is ever replayed.
pub(super) fn begin(db: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    let mut retries = 2;
    loop {
        // Keep exclusive access across attempts. A successful transaction
        // borrows this connection for the rest of the caller's operation.
        match Transaction::new_unchecked(db, TransactionBehavior::Immediate) {
            Err(e) if retries > 0 && busy(&e) && db.is_autocommit() => retries -= 1,
            result => return result,
        }
    }
}

/// Use the same absolute path as the store. The map holds neither a
/// connection nor a world alive. Never wait for disk or a turn inside it.
pub(super) fn queue(path: &Path) -> Arc<Mutex<()>> {
    static QUEUES: Mutex<BTreeMap<PathBuf, Weak<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    let mut queues = QUEUES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(queue) = queues.get(path).and_then(Weak::upgrade) {
        return queue;
    }
    queues.retain(|_, queue| queue.strong_count() != 0);
    let queue = Arc::new(Mutex::new(()));
    queues.insert(path.to_owned(), Arc::downgrade(&queue));
    queue
}

// This mutex owns no data. Each window keeps its own verified connection,
// poison state and error reporting.
pub(super) fn turn(queue: &Mutex<()>) -> MutexGuard<'_, ()> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Writer {
    pub(super) queue: Arc<Mutex<()>>,
    db: Option<Mutex<Connection>>,
}

impl Writer {
    pub(super) fn new(queue: Arc<Mutex<()>>, db: Connection) -> Self {
        Self {
            queue,
            db: Some(Mutex::new(db)),
        }
    }

    pub(super) fn lock(&self) -> LockResult<MutexGuard<'_, Connection>> {
        self.db.as_ref().expect("live Maxless writer").lock()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // The last connection can take an exclusive lock to checkpoint
        // and remove the WAL. Finish that before the next window opens.
        let _turn = turn(&self.queue);
        drop(self.db.take());
    }
}
