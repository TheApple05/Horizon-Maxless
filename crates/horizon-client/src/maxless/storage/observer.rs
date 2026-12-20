//! Adjacent terrain shares a read-only connection for the lifetime of its samplers.
use super::*;
use std::{path::PathBuf, sync::Weak};

pub(super) struct Observer {
    path: PathBuf,
    identity: Vec<u8>,
    cached: Mutex<Weak<Mutex<Connection>>>,
}

impl Observer {
    pub(super) fn new(path: PathBuf, identity: Vec<u8>) -> Self {
        Self {
            path,
            identity,
            cached: Mutex::new(Weak::new()),
        }
    }
}

impl Store {
    pub(super) fn observer(&self, seed: i64, window: &Window) -> Result<Arc<Mutex<Connection>>> {
        self.check()?;
        let observer = &self.observer;
        if self.owner != window.origin || identity(seed, window)? != observer.identity {
            return Err("wrong adjacent Maxless owner".into());
        }
        let mut cached = observer
            .cached
            .lock()
            .map_err(|_| "Maxless observer cache poisoned")?;
        if let Some(reader) = cached.upgrade() {
            drop(cached);
            {
                let db = reader.lock().map_err(|_| "Maxless observer poisoned")?;
                verify_database(&db, &observer.path, &observer.identity)?;
            }
            return Ok(reader);
        }

        let db = Connection::open_with_flags(
            &observer.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(75))?;
        db.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA query_only = ON;")?;
        verify_database(&db, &observer.path, &observer.identity)?;
        let reader = Arc::new(Mutex::new(db));
        *cached = Arc::downgrade(&reader);
        Ok(reader)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Store, Window) {
        let dir = tempfile::tempdir().unwrap();
        create_test_store(dir.path()).unwrap();
        let window = test_window(128.into());
        let store = Store::with_generator(dir.path(), window.origin.clone(), empty_column).unwrap();
        (dir, store, window)
    }

    #[test]
    fn observer_reads_commits_without_either_gameplay_lock_and_closes_with_last_sampler() {
        let (_dir, store, window) = fixture();
        let game_reader = store.reader.lock().unwrap();
        let game_writer = store.writer.lock().unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let reader = std::thread::scope(|scope| {
            scope.spawn(|| {
                let result = store.observer(0, &window).map_err(|err| err.to_string());
                let _ = send.send(result);
            });
            let result = recv.recv_timeout(Duration::from_secs(5));
            // Release both locks before joining, even on regression.
            drop((game_reader, game_writer));
            result
        })
        .unwrap()
        .unwrap();
        let second = store.observer(0, &window).unwrap();
        assert!(Arc::ptr_eq(&reader, &second));
        {
            let db = reader.lock().unwrap();
            assert!(db.is_readonly(rusqlite::MAIN_DB).unwrap());
            assert!(db.is_autocommit());
            assert!(db.execute_batch("CREATE TEMP TABLE scratch (x)").is_err());
            assert!(db.execute("DELETE FROM world", []).is_err());
        }
        store
            .writer
            .lock()
            .unwrap()
            .pragma_update(None, "user_version", SPARSE_FORMAT)
            .unwrap();
        assert_eq!(
            reader
                .lock()
                .unwrap()
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            SPARSE_FORMAT
        );
        let weak = Arc::downgrade(&reader);
        drop((reader, second));
        assert!(weak.upgrade().is_none());
        assert!(store.observer(0, &window).is_ok());
    }

    #[test]
    fn observer_rejects_mismatched_owners_and_rechecks_a_cached_database() {
        let (_dir, store, window) = fixture();
        let _live = store.observer(0, &window).unwrap();
        let mut changed = window.clone();
        changed.spawn_origin += 128;
        assert!(store.observer(0, &changed).is_ok());
        assert!(store.observer(1, &window).is_err());
        changed.origin += 16;
        assert!(store.observer(0, &changed).is_err());
        changed = window.clone();
        changed.settings.structures = !changed.settings.structures;
        assert!(store.observer(0, &changed).is_err());
        changed = window.clone();
        changed.world_id[0] ^= 1;
        assert!(store.observer(0, &changed).is_err());
        store
            .writer
            .lock()
            .unwrap()
            .pragma_update(None, "user_version", 999)
            .unwrap();
        assert!(store.observer(0, &window).is_err());
        {
            let writer = store.writer.lock().unwrap();
            writer.pragma_update(None, "user_version", FORMAT).unwrap();
            writer
                .execute(
                    "UPDATE world SET identity=?1",
                    [identity(0, &changed).unwrap()],
                )
                .unwrap();
        }
        assert!(store.observer(0, &window).is_err());
        assert!(store.observer(0, &changed).is_err());
        assert!(store.check().is_ok());
    }

    #[test]
    fn observer_neither_creates_a_missing_database_nor_migrates_a_compatible_one() {
        let (dir, mut store, window) = fixture();
        let missing = dir.path().join("missing.sqlite3");
        let existing = std::mem::replace(&mut store.observer.path, missing.clone());
        assert!(store.observer(0, &window).is_err());
        assert!(!missing.exists());
        store.observer.path = existing;

        store.writer.lock().unwrap().execute_batch(
            "DROP INDEX returns_by_digest; ALTER TABLE prefixes DROP COLUMN digest; PRAGMA user_version=6;",
        ).unwrap();
        let reader = store.observer(0, &window).unwrap();
        let db = reader.lock().unwrap();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            6
        );
        assert!(db.prepare("SELECT digest FROM prefixes").is_err());
    }
}
