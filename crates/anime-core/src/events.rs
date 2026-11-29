//! Library change notifications for the UI.
//!
//! Two delivery styles share one bus:
//! - [`EventBus::subscribe`] returns a `std::sync::mpsc::Receiver` the UI can
//!   drain with `try_recv` each frame (never blocks).
//! - [`EventBus::on_event`] registers a callback, called synchronously on
//!   whichever engine thread produced the event. Keep it tiny (push to a
//!   queue, wake the UI loop); never block or call back into slow
//!   `Library` methods from it.
//!
//! Events are hints to refetch, not data: the UI re-reads the affected view
//! (on a background thread) when it hears one.

use parking_lot::Mutex;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// Something in the library changed.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoreEvent {
    /// A scan job began. `full` is false for a single-folder (watcher) job.
    ScanStarted { full: bool, trigger: String },
    /// Scan heartbeat, throttled to at most ~4 per second.
    ScanProgress {
        titles_found: i64,
        episodes_indexed: i64,
        current_path: Option<String>,
    },
    /// A scan job ended (successfully or not).
    ScanFinished {
        full: bool,
        titles_found: i64,
        episodes_indexed: i64,
        last_error: Option<String>,
    },
    /// The set of titles/episodes may have changed (scan finished, legacy
    /// migration finished): refetch the library, Continue and any open title.
    LibraryChanged,
    /// Watch state, favourites or progress of one title changed: refetch
    /// that title's detail and card.
    TitleChanged { title_id: i64 },
    /// The Continue Watching row should be refetched.
    ContinueChanged,
    /// An episode thumbnail file was written.
    ThumbnailReady { episode_id: i64 },
    /// A title's poster changed (AniList/Kitsu backfill, cover switcher,
    /// or an extracted cover).
    ArtUpdated { title_id: i64 },
    /// Settings were saved.
    SettingsChanged,
    /// Playback progress was persisted (1 Hz while playing).
    PlaybackProgress {
        episode_id: i64,
        title_id: i64,
        position_ms: i64,
    },
    /// Playback crossed the watched threshold; the episode is now watched.
    /// `title_completed` is true when that finished the whole title.
    EpisodeCompleted {
        episode_id: i64,
        title_id: i64,
        title_completed: bool,
    },
}

type Callback = Arc<dyn Fn(&CoreEvent) + Send + Sync>;

/// Identifier returned by [`EventBus::on_event`], for removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ListenerId(u64);

#[derive(Default)]
struct BusInner {
    senders: Vec<Sender<CoreEvent>>,
    callbacks: Vec<(u64, Callback)>,
    next_id: u64,
}

/// Cheap to clone; all clones share subscribers.
#[derive(Clone, Default)]
pub struct EventBus {
    inner: Arc<Mutex<BusInner>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// New channel subscriber. Dropping the receiver unsubscribes.
    pub fn subscribe(&self) -> Receiver<CoreEvent> {
        let (tx, rx) = channel();
        self.inner.lock().senders.push(tx);
        rx
    }

    /// Register a callback (see module docs for its threading contract).
    pub fn on_event(&self, f: impl Fn(&CoreEvent) + Send + Sync + 'static) -> ListenerId {
        let mut inner = self.inner.lock();
        inner.next_id += 1;
        let id = inner.next_id;
        inner.callbacks.push((id, Arc::new(f)));
        ListenerId(id)
    }

    pub fn remove_listener(&self, id: ListenerId) {
        self.inner.lock().callbacks.retain(|(i, _)| *i != id.0);
    }

    pub fn emit(&self, event: CoreEvent) {
        // never hold the lock while running user callbacks
        let callbacks: Vec<Callback> = {
            let mut inner = self.inner.lock();
            inner.senders.retain(|tx| tx.send(event.clone()).is_ok());
            inner.callbacks.iter().map(|(_, f)| f.clone()).collect()
        };
        for f in callbacks {
            f(&event);
        }
    }
}
