//! 100ms-debounced `notify` filesystem watcher for user config and theme files.

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use thiserror::Error;

/// Default debounce window (~100ms) matching Normie's file-watching specification.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(100);

/// Structured reload events emitted by [`ConfigWatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WatchEvent {
    SettingsChanged,
    SplitsChanged,
    KeymapChanged,
    SnippetsChanged,
    ThemesChanged,
}

/// Errors returned when starting the configuration filesystem watcher.
#[derive(Debug, Error)]
pub enum WatchError {
    #[error("failed to prepare watched directory: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to initialize filesystem watcher: {0}")]
    Notify(#[from] notify::Error),
}

enum Msg {
    Notify(notify::Result<Event>),
    Stop,
}

/// Watches Normie's user-data directory (`settings.json`, `splits.json`, `keymap.json`,
/// `snippets.json`, and `themes/*.json`) and emits debounced [`WatchEvent`] batches.
pub struct ConfigWatcher {
    tx: mpsc::Sender<Msg>,
    watcher: Option<Arc<Mutex<RecommendedWatcher>>>,
    worker: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// Starts watching `user_data_dir` with [`DEFAULT_DEBOUNCE`] (100ms).
    pub fn start_default<F>(
        user_data_dir: impl AsRef<Path>,
        on_events: F,
    ) -> Result<Self, WatchError>
    where
        F: Fn(Vec<WatchEvent>) + Send + 'static,
    {
        Self::start(user_data_dir, DEFAULT_DEBOUNCE, on_events)
    }

    /// Starts watching `user_data_dir` with a custom `debounce` duration.
    pub fn start<F>(
        user_data_dir: impl AsRef<Path>,
        debounce: Duration,
        on_events: F,
    ) -> Result<Self, WatchError>
    where
        F: Fn(Vec<WatchEvent>) + Send + 'static,
    {
        let root_raw = user_data_dir.as_ref();
        std::fs::create_dir_all(root_raw)?;
        let root = std::fs::canonicalize(root_raw)?;
        let themes_dir = root.join("themes");

        let (tx, rx) = mpsc::channel::<Msg>();
        let event_tx = tx.clone();

        let notify_cfg = Config::default().with_fsevent_latency(Duration::ZERO);
        let mut raw_watcher = RecommendedWatcher::new(
            move |res| {
                let _ = event_tx.send(Msg::Notify(res));
            },
            notify_cfg,
        )?;

        raw_watcher.watch(&root, RecursiveMode::NonRecursive)?;
        let mut themes_watched = false;
        if themes_dir.is_dir() {
            raw_watcher.watch(&themes_dir, RecursiveMode::NonRecursive)?;
            themes_watched = true;
        }

        let watcher_arc = Arc::new(Mutex::new(raw_watcher));
        let worker_watcher = Arc::clone(&watcher_arc);

        let worker = std::thread::Builder::new()
            .name("normie-config-watcher".to_string())
            .spawn(move || {
                run_debounce_loop(
                    rx,
                    root,
                    themes_dir,
                    themes_watched,
                    worker_watcher,
                    debounce,
                    on_events,
                );
            })?;

        Ok(Self {
            tx,
            watcher: Some(watcher_arc),
            worker: Some(worker),
        })
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        // Drop the notify watcher before joining so FSEvents/kqueue callbacks stop sending.
        self.watcher.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn classify_path(path: &Path, root: &Path, themes_dir: &Path) -> Option<WatchEvent> {
    let parent = path.parent()?;
    let file_name = path.file_name()?.to_str()?;

    // Ignore atomic write temp files (e.g. `.settings.json.tmp.*`) and legacy Electron cache.
    if file_name.starts_with('.') || file_name == "snapshot.json" {
        return None;
    }

    if parent == root {
        return match file_name {
            "settings.json" => Some(WatchEvent::SettingsChanged),
            "splits.json" => Some(WatchEvent::SplitsChanged),
            "keymap.json" => Some(WatchEvent::KeymapChanged),
            "snippets.json" => Some(WatchEvent::SnippetsChanged),
            _ => None,
        };
    }

    if parent == themes_dir
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Some(WatchEvent::ThemesChanged);
    }

    None
}

fn run_debounce_loop<F>(
    rx: mpsc::Receiver<Msg>,
    root: PathBuf,
    themes_dir: PathBuf,
    mut themes_watched: bool,
    watcher: Arc<Mutex<RecommendedWatcher>>,
    debounce: Duration,
    on_events: F,
) where
    F: Fn(Vec<WatchEvent>) + Send + 'static,
{
    let mut pending: BTreeMap<WatchEvent, Instant> = BTreeMap::new();

    loop {
        let timeout = pending
            .values()
            .min()
            .map(|&deadline| deadline.saturating_duration_since(Instant::now()));

        let msg = match timeout {
            Some(dur) => match rx.recv_timeout(dur) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };

        let now = Instant::now();
        if let Some(msg) = msg {
            match msg {
                Msg::Stop => break,
                Msg::Notify(Ok(event)) => {
                    for path in &event.paths {
                        if !themes_watched
                            && path == &themes_dir
                            && themes_dir.is_dir()
                            && let Ok(mut w) = watcher.lock()
                            && w.watch(&themes_dir, RecursiveMode::NonRecursive).is_ok()
                        {
                            themes_watched = true;
                            pending.insert(WatchEvent::ThemesChanged, now + debounce);
                        }
                        if let Some(kind) = classify_path(path, &root, &themes_dir) {
                            pending.insert(kind, now + debounce);
                        }
                    }
                }
                Msg::Notify(Err(_)) => {}
            }
        }

        let now = Instant::now();
        let ready: Vec<WatchEvent> = pending
            .iter()
            .filter_map(|(&kind, &deadline)| (deadline <= now).then_some(kind))
            .collect();

        if !ready.is_empty() {
            for kind in &ready {
                pending.remove(kind);
            }
            on_events(ready);
        }
    }
}
