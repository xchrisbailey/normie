//! 32-`Thread` LRU cache and background prefetcher holding pre-sanitized Reader documents.

use crate::domain::{Address, AttachmentInfo, ThreadMessage, ThreadRow};
use crate::sanitize::{SanitizeOptions, SanitizedHtml, sanitize_html};
use crate::store::{Store, StoreError};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Default maximum number of pre-sanitized `Thread` documents retained in the LRU cache.
pub const READER_CACHE_CAPACITY: usize = 32;

/// One message prepared for Reader display, retaining sanitized variants without re-parsing on open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMessage {
    pub id: i64,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub date: i64,
    pub subject: String,
    pub text: Option<String>,
    pub raw_html: Option<String>,
    pub images_allowed_by_sender: bool,
    pub attachments: Vec<AttachmentInfo>,
    pub sanitized_blocked: Option<SanitizedHtml>,
    pub sanitized_allowed: Option<SanitizedHtml>,
}

impl PreparedMessage {
    /// Prepares a [`ThreadMessage`] by pre-sanitizing its HTML in the active image mode.
    pub fn from_message(msg: ThreadMessage) -> Self {
        let (sanitized_blocked, sanitized_allowed) = match msg.html.as_deref() {
            Some(html) if msg.images_allowed => (
                None,
                Some(sanitize_html(html, SanitizeOptions { allow_remote: true })),
            ),
            Some(html) => (
                Some(sanitize_html(
                    html,
                    SanitizeOptions {
                        allow_remote: false,
                    },
                )),
                None,
            ),
            None => (None, None),
        };
        Self {
            id: msg.id,
            from: msg.from,
            to: msg.to,
            date: msg.date,
            subject: msg.subject,
            text: msg.text,
            raw_html: msg.html,
            images_allowed_by_sender: msg.images_allowed,
            attachments: msg.attachments,
            sanitized_blocked,
            sanitized_allowed,
        }
    }

    /// Returns the sanitized HTML for this message, honoring `session_allowed` and `images_allowed_by_sender`.
    pub fn sanitized_html(&mut self, session_allowed: bool) -> Option<&SanitizedHtml> {
        let allow = self.images_allowed_by_sender || session_allowed;
        if allow {
            if self.sanitized_allowed.is_none()
                && let Some(raw) = self.raw_html.as_deref()
            {
                self.sanitized_allowed =
                    Some(sanitize_html(raw, SanitizeOptions { allow_remote: true }));
            }
            self.sanitized_allowed.as_ref()
        } else {
            if self.sanitized_blocked.is_none()
                && let Some(raw) = self.raw_html.as_deref()
            {
                self.sanitized_blocked = Some(sanitize_html(
                    raw,
                    SanitizeOptions {
                        allow_remote: false,
                    },
                ));
            }
            self.sanitized_blocked.as_ref()
        }
    }

    /// Returns the already-sanitized HTML matching `session_allowed` / `images_allowed_by_sender` without mutating.
    pub fn cached_sanitized(&self, session_allowed: bool) -> Option<&SanitizedHtml> {
        let allow = self.images_allowed_by_sender || session_allowed;
        if allow {
            self.sanitized_allowed
                .as_ref()
                .or(self.sanitized_blocked.as_ref())
        } else {
            self.sanitized_blocked
                .as_ref()
                .or(self.sanitized_allowed.as_ref())
        }
    }

    /// Number of remote image references found in this message's HTML (if any).
    pub fn remote_image_count(&self) -> usize {
        self.sanitized_blocked
            .as_ref()
            .or(self.sanitized_allowed.as_ref())
            .map(|s| s.remote_images)
            .unwrap_or(0)
    }

    /// Whether remote images are currently blocked for this message.
    pub fn has_blocked_remote_images(&self, session_allowed: &HashSet<i64>) -> bool {
        !self.images_allowed_by_sender
            && !session_allowed.contains(&self.id)
            && self.remote_image_count() > 0
    }

    /// Returns `true` when this message's body has not been downloaded into SQLite yet.
    pub fn is_body_pending(&self) -> bool {
        self.raw_html.is_none() && self.text.is_none()
    }
}

/// Pre-sanitized Reader document for a single `Thread`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedThread {
    pub key: String,
    pub account_id: String,
    pub thread_key: String,
    pub subject: String,
    pub messages: Vec<PreparedMessage>,
}

impl PreparedThread {
    /// Builds a [`PreparedThread`] from raw [`ThreadMessage`]s, pre-sanitizing all HTML bodies.
    pub fn from_messages(
        account_id: impl Into<String>,
        thread_key: impl Into<String>,
        subject: impl Into<String>,
        messages: Vec<ThreadMessage>,
    ) -> Self {
        let account_id = account_id.into();
        let thread_key = thread_key.into();
        let key = crate::domain::thread_row_key(&account_id, &thread_key);
        Self {
            key,
            account_id,
            thread_key,
            subject: subject.into(),
            messages: messages
                .into_iter()
                .map(PreparedMessage::from_message)
                .collect(),
        }
    }

    /// Returns whether any message in this `Thread` currently has blocked remote images.
    pub fn has_blocked_remote_images(&self, session_allowed: &HashSet<i64>) -> bool {
        self.messages
            .iter()
            .any(|m| m.has_blocked_remote_images(session_allowed))
    }

    /// Returns whether any message in this `Thread` may load remote images under CSP.
    pub fn allows_any_remote_images(&self, session_allowed: &HashSet<i64>) -> bool {
        self.messages.iter().any(|m| {
            m.raw_html.is_some() && (m.images_allowed_by_sender || session_allowed.contains(&m.id))
        })
    }

    /// Returns unique lowercased sender addresses whose remote images are currently blocked.
    pub fn blocked_senders(&self, session_allowed: &HashSet<i64>) -> Vec<String> {
        let mut out = Vec::new();
        for m in &self.messages {
            if m.has_blocked_remote_images(session_allowed)
                && let Some(from) = &m.from
            {
                let addr = from.address.trim().to_ascii_lowercase();
                if !addr.is_empty() && !out.contains(&addr) {
                    out.push(addr);
                }
            }
        }
        out
    }

    /// Returns message IDs whose remote images are currently blocked.
    pub fn blocked_message_ids(&self, session_allowed: &HashSet<i64>) -> Vec<i64> {
        self.messages
            .iter()
            .filter(|m| m.has_blocked_remote_images(session_allowed))
            .map(|m| m.id)
            .collect()
    }

    /// Returns `true` when any message in this `Thread` still awaits body download.
    pub fn has_pending_bodies(&self) -> bool {
        self.messages.iter().any(PreparedMessage::is_body_pending)
    }
}

/// Pure 32-`Thread` LRU cache of pre-sanitized Reader documents.
pub struct ReaderCache {
    capacity: usize,
    entries: HashMap<String, PreparedThread>,
    /// Front = least recently used, back = most recently used.
    order: VecDeque<String>,
}

impl Default for ReaderCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ReaderCache {
    pub fn new() -> Self {
        Self::with_capacity(READER_CACHE_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::with_capacity(capacity.max(1)),
            order: VecDeque::with_capacity(capacity.max(1)),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub fn peek(&self, key: &str) -> Option<&PreparedThread> {
        self.entries.get(key)
    }

    pub fn get(&mut self, key: &str) -> Option<&PreparedThread> {
        if self.entries.contains_key(key) {
            self.touch(key);
        }
        self.entries.get(key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut PreparedThread> {
        if self.entries.contains_key(key) {
            self.touch(key);
        }
        self.entries.get_mut(key)
    }

    pub fn insert(&mut self, doc: PreparedThread) {
        let key = doc.key.clone();
        self.entries.insert(key.clone(), doc);
        self.touch(&key);
        while self.entries.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn invalidate(&mut self, key: &str) -> bool {
        let removed = self.entries.remove(key).is_some();
        if removed {
            self.order.retain(|k| k != key);
        }
        removed
    }

    pub fn invalidate_sender(&mut self, address: &str) -> usize {
        let target = address.trim().to_ascii_lowercase();
        if target.is_empty() {
            return 0;
        }
        let doomed: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, doc)| {
                doc.messages.iter().any(|m| {
                    m.from
                        .as_ref()
                        .is_some_and(|a| a.address.trim().eq_ignore_ascii_case(&target))
                })
            })
            .map(|(k, _)| k.clone())
            .collect();
        let count = doomed.len();
        for key in &doomed {
            self.entries.remove(key);
        }
        if count > 0 {
            self.order.retain(|k| self.entries.contains_key(k));
        }
        count
    }

    pub fn invalidate_account(&mut self, account_id: &str) -> usize {
        let doomed: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, doc)| doc.account_id == account_id)
            .map(|(k, _)| k.clone())
            .collect();
        let count = doomed.len();
        for key in &doomed {
            self.entries.remove(key);
        }
        if count > 0 {
            self.order.retain(|k| self.entries.contains_key(k));
        }
        count
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn touch(&mut self, key: &str) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_string());
    }
}

#[derive(Debug, Clone)]
struct PrefetchTarget {
    key: String,
    account_id: String,
    thread_key: String,
    subject: String,
}

enum PrefetchMsg {
    Load(PrefetchTarget),
    Shutdown,
}

pub type ReadyCallback = Arc<dyn Fn(&str) + Send + Sync>;

struct PrefetchShared {
    cache: ReaderCache,
    inflight: HashSet<String>,
    on_ready: Option<ReadyCallback>,
}

struct PrefetchInner {
    store: Store,
    shared: Mutex<PrefetchShared>,
    tx: Sender<PrefetchMsg>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for PrefetchInner {
    fn drop(&mut self) {
        let _ = self.tx.send(PrefetchMsg::Shutdown);
        if let Ok(mut guard) = self.handle.lock()
            && let Some(h) = guard.take()
        {
            let _ = h.join();
        }
    }
}

/// Thread-safe 32-`Thread` LRU cache with a background worker prefetching selected and adjacent `Thread`s.
#[derive(Clone)]
pub struct ReaderPrefetcher {
    inner: Arc<PrefetchInner>,
}

impl ReaderPrefetcher {
    pub fn new(store: Store) -> Self {
        Self::with_capacity(store, READER_CACHE_CAPACITY)
    }

    pub fn with_capacity(store: Store, capacity: usize) -> Self {
        let (tx, rx) = mpsc::channel::<PrefetchMsg>();
        let inner = Arc::new(PrefetchInner {
            store: store.clone(),
            shared: Mutex::new(PrefetchShared {
                cache: ReaderCache::with_capacity(capacity),
                inflight: HashSet::new(),
                on_ready: None,
            }),
            tx,
            handle: Mutex::new(None),
        });

        let worker_weak = Arc::downgrade(&inner);
        let handle = std::thread::Builder::new()
            .name("normie-reader-prefetch".to_string())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    let target = match msg {
                        PrefetchMsg::Load(t) => t,
                        PrefetchMsg::Shutdown => break,
                    };
                    let Some(shared_arc) = worker_weak.upgrade() else {
                        break;
                    };

                    let already_cached = shared_arc
                        .shared
                        .lock()
                        .map(|g| g.cache.contains(&target.key))
                        .unwrap_or(false);
                    if already_cached {
                        if let Ok(mut g) = shared_arc.shared.lock() {
                            g.inflight.remove(&target.key);
                        }
                        continue;
                    }

                    let loaded = shared_arc
                        .store
                        .thread_messages(&target.account_id, &target.thread_key);
                    let cb = if let Ok(mut g) = shared_arc.shared.lock() {
                        let still_inflight = g.inflight.remove(&target.key);
                        if still_inflight && let Ok(messages) = loaded {
                            let doc = PreparedThread::from_messages(
                                &target.account_id,
                                &target.thread_key,
                                &target.subject,
                                messages,
                            );
                            if !doc.has_pending_bodies() {
                                g.cache.insert(doc);
                                g.on_ready.clone()
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(cb) = cb {
                        cb(&target.key);
                    }
                }
            })
            .ok();

        if let Ok(mut guard) = inner.handle.lock() {
            *guard = handle;
        }

        Self { inner }
    }

    /// Registers a callback invoked from the background worker whenever a `Thread` finishes prefetching.
    pub fn set_on_ready(&self, cb: ReadyCallback) {
        if let Ok(mut g) = self.inner.shared.lock() {
            g.on_ready = Some(cb);
        }
    }

    pub fn cache_len(&self) -> usize {
        self.inner.shared.lock().map(|g| g.cache.len()).unwrap_or(0)
    }

    pub fn get(&self, key: &str) -> Option<PreparedThread> {
        self.inner
            .shared
            .lock()
            .ok()
            .and_then(|mut g| g.cache.get(key).cloned())
    }

    /// Updates a cached [`PreparedThread`] in place (for example after `i` session-level image unlock).
    pub fn update_cached(&self, key: &str, f: impl FnOnce(&mut PreparedThread)) {
        if let Ok(mut g) = self.inner.shared.lock()
            && let Some(doc) = g.cache.get_mut(key)
        {
            f(doc);
        }
    }

    pub fn contains(&self, key: &str) -> bool {
        self.inner
            .shared
            .lock()
            .map(|g| g.cache.contains(key))
            .unwrap_or(false)
    }

    /// Returns a cached [`PreparedThread`] immediately, or loads & sanitizes synchronously on miss.
    pub fn open_sync(
        &self,
        account_id: &str,
        thread_key: &str,
        subject: &str,
    ) -> Result<PreparedThread, StoreError> {
        let key = crate::domain::thread_row_key(account_id, thread_key);
        if let Some(hit) = self.get(&key) {
            if !hit.has_pending_bodies() {
                return Ok(hit);
            }
            self.invalidate(&key);
        }
        let messages = self.inner.store.thread_messages(account_id, thread_key)?;
        let doc = PreparedThread::from_messages(account_id, thread_key, subject, messages);
        if let Ok(mut g) = self.inner.shared.lock() {
            g.inflight.remove(&key);
            if !doc.has_pending_bodies() {
                g.cache.insert(doc.clone());
            }
        }
        Ok(doc)
    }

    /// Queues background prefetch of the selected `Thread` and adjacent `Thread`s within `radius`.
    pub fn prefetch_adjacent(&self, rows: &[ThreadRow], selected: usize, radius: usize) {
        if rows.is_empty() {
            return;
        }
        let center = selected.min(rows.len() - 1);
        let mut order = Vec::with_capacity(radius * 2 + 1);
        order.push(center);
        for offset in 1..=radius {
            if center + offset < rows.len() {
                order.push(center + offset);
            }
            if center >= offset {
                order.push(center - offset);
            }
        }

        let mut targets = Vec::new();
        if let Ok(mut g) = self.inner.shared.lock() {
            for idx in order {
                let row = &rows[idx];
                if !g.cache.contains(&row.key) && g.inflight.insert(row.key.clone()) {
                    targets.push(PrefetchTarget {
                        key: row.key.clone(),
                        account_id: row.account_id.clone(),
                        thread_key: row.thread_key.clone(),
                        subject: row.subject.clone(),
                    });
                }
            }
        }

        for target in targets {
            let _ = self.inner.tx.send(PrefetchMsg::Load(target));
        }
    }

    pub fn invalidate(&self, key: &str) {
        if let Ok(mut g) = self.inner.shared.lock() {
            g.cache.invalidate(key);
            g.inflight.remove(key);
        }
    }

    pub fn invalidate_sender(&self, address: &str) {
        if let Ok(mut g) = self.inner.shared.lock() {
            g.cache.invalidate_sender(address);
        }
    }

    pub fn invalidate_account(&self, account_id: &str) {
        let prefix = format!("{account_id}:");
        if let Ok(mut g) = self.inner.shared.lock() {
            g.cache.invalidate_account(account_id);
            g.inflight.retain(|k| !k.starts_with(&prefix));
        }
    }
}
