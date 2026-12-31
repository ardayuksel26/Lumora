//! Deferred, coalesced writes of the files that change with every message.

use super::{StoredDm, StoredFriend, write_atomic};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak, mpsc},
    time::Duration,
};

/// How long after the first change the files are written.
pub(super) const FLUSH_DELAY: Duration = Duration::from_secs(1);

/// Latest version of a file that is not on disk yet. Serialized only when written.
pub(super) enum Doc {
    Friends(Vec<StoredFriend>),
    Dm(Vec<StoredDm>),
}

impl Doc {
    fn to_bytes(&self) -> serde_json::Result<Vec<u8>> {
        match self {
            Doc::Friends(v) => serde_json::to_vec_pretty(v),
            Doc::Dm(v) => serde_json::to_vec_pretty(v),
        }
    }
}

pub(super) struct Inner {
    pub(super) dir: PathBuf,
    /// Keyed by path relative to `dir`.
    pending: Mutex<HashMap<String, Doc>>,
    /// Held for a whole flush, so two flushes never write the same file at once or out of
    /// order. Lock order: `io`, then `pending`.
    io: Mutex<()>,
    /// Wakes the writer thread; started on the first deferred write.
    wake: Mutex<Option<mpsc::Sender<()>>>,
}

/// Every store with a directory, for [`flush_all`].
static STORES: Mutex<Vec<Weak<Inner>>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes the pending changes of every store in this process.
pub fn flush_all() {
    let stores: Vec<Arc<Inner>> = lock(&STORES).iter().filter_map(Weak::upgrade).collect();
    for s in stores {
        s.flush();
    }
}

impl Inner {
    pub(super) fn new(dir: PathBuf) -> Arc<Self> {
        let inner = Arc::new(Self {
            dir,
            pending: Mutex::default(),
            io: Mutex::default(),
            wake: Mutex::default(),
        });
        let mut stores = lock(&STORES);
        stores.retain(|s| s.strong_count() > 0);
        stores.push(Arc::downgrade(&inner));
        inner
    }

    pub(super) fn pending(&self, rel: &str) -> Option<Vec<u8>> {
        lock(&self.pending).get(rel).and_then(|d| d.to_bytes().ok())
    }

    pub(super) fn defer(self: &Arc<Self>, rel: String, doc: Doc) {
        let was_idle = {
            let mut pending = lock(&self.pending);
            let was_idle = pending.is_empty();
            pending.insert(rel, doc);
            was_idle
        };
        // Otherwise the writer is already counting down for an earlier change.
        if was_idle && !self.wake_writer() {
            self.flush();
        }
    }

    fn wake_writer(self: &Arc<Self>) -> bool {
        let mut wake = lock(&self.wake);
        if wake.is_none() {
            let (tx, rx) = mpsc::channel();
            let weak = Arc::downgrade(self);
            let spawned = std::thread::Builder::new()
                .name("lumora-store".into())
                .spawn(move || writer(rx, weak));
            match spawned {
                Ok(_) => *wake = Some(tx),
                Err(e) => tracing::warn!("storage writer thread: {e}"),
            }
        }
        wake.as_ref().is_some_and(|tx| tx.send(()).is_ok())
    }

    /// Writes everything pending. Returns false if something could not be written; that
    /// stays pending.
    pub(super) fn flush(&self) -> bool {
        let _io = lock(&self.io);
        let docs = std::mem::take(&mut *lock(&self.pending));
        let mut ok = true;
        for (rel, doc) in docs {
            let path = self.dir.join(&rel);
            let written = doc
                .to_bytes()
                .map_err(std::io::Error::from)
                .and_then(|bytes| write_atomic(&path, &bytes));
            if let Err(e) = written {
                tracing::warn!("could not write {}: {e}", path.display());
                // Retry later unless a newer version has arrived meanwhile.
                lock(&self.pending).entry(rel).or_insert(doc);
                ok = false;
            }
        }
        ok
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.flush();
    }
}

fn writer(rx: mpsc::Receiver<()>, store: Weak<Inner>) {
    // Ends when the store is dropped (the sender goes with it).
    while rx.recv().is_ok() {
        loop {
            std::thread::sleep(FLUSH_DELAY);
            let Some(s) = store.upgrade() else { return };
            if s.flush() {
                break;
            }
        }
    }
}
