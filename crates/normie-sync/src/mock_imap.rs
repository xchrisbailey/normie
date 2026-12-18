//! Reusable in-process Tokio mock IMAP server harness for integration tests.

use crate::provider::matches_raw_message;
use base64::Engine as _;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use mail_parser::MessageParser;
use normie_core::search::parse_search_query;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, broadcast};

/// A message stored inside a [`MockImapServer`] mailbox.
#[derive(Debug, Clone)]
pub struct MockMessage {
    pub uid: u32,
    pub modseq: u64,
    pub gmail_msg_id: u64,
    pub gmail_thr_id: u64,
    pub flags: Vec<String>,
    pub labels: Vec<String>,
    pub internal_date_ms: i64,
    pub raw: Vec<u8>,
}

/// Configuration for a mailbox in [`MockImapServer`].
#[derive(Debug, Clone)]
pub struct MockMailbox {
    pub path: String,
    pub attributes: Vec<String>,
    pub uid_validity: u32,
    pub uid_next: u32,
    pub highest_modseq: u64,
    pub messages: BTreeMap<u32, MockMessage>,
    pub vanished_since: Vec<(u64, u32)>,
}

impl MockMailbox {
    pub fn new(path: impl Into<String>, attributes: Vec<String>, uid_validity: u32) -> Self {
        Self {
            path: path.into(),
            attributes,
            uid_validity,
            uid_next: 1,
            highest_modseq: 1,
            messages: BTreeMap::new(),
            vanished_since: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
enum IdlePush {
    Exists {
        mailbox: String,
        count: usize,
    },
    Flags {
        mailbox: String,
        seq: u32,
        uid: u32,
        flags: Vec<String>,
        labels: Vec<String>,
        modseq: u64,
    },
    Expunge {
        mailbox: String,
        seq: u32,
        uid: u32,
    },
}

/// Fault injected on the next `UID STORE`, `UID MOVE`, or `UID COPY` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockFault {
    Reject(String),
    DropConnection,
}

#[derive(Debug)]
struct CommandStall {
    prefix_upper: String,
    stalled_tx: tokio::sync::oneshot::Sender<()>,
    release_rx: tokio::sync::oneshot::Receiver<()>,
}

/// Shared mutable state of a [`MockImapServer`].
#[derive(Debug)]
pub struct MockImapState {
    pub capabilities: Vec<String>,
    pub mailboxes: BTreeMap<String, MockMailbox>,
    pub expected_user: Option<String>,
    pub expected_password: Option<String>,
    pub rejected_error: Option<String>,
    pub fail_next_select: Option<String>,
    pub fail_store_or_move: VecDeque<MockFault>,
    pub recorded_commands: Vec<String>,
    command_stalls: VecDeque<CommandStall>,
    next_gmail_id: u64,
}

impl Default for MockImapState {
    fn default() -> Self {
        Self::gmail()
    }
}

impl MockImapState {
    /// Default Gmail-like capabilities and mailboxes (`INBOX`, `[Gmail]/All Mail`, `[Gmail]/Sent Mail`, `[Gmail]/Drafts`).
    pub fn gmail() -> Self {
        let mut mailboxes = BTreeMap::new();
        mailboxes.insert(
            "INBOX".to_string(),
            MockMailbox::new("INBOX", vec!["\\HasNoChildren".to_string()], 100),
        );
        mailboxes.insert(
            "[Gmail]/All Mail".to_string(),
            MockMailbox::new(
                "[Gmail]/All Mail",
                vec!["\\HasNoChildren".to_string(), "\\All".to_string()],
                101,
            ),
        );
        mailboxes.insert(
            "[Gmail]/Sent Mail".to_string(),
            MockMailbox::new(
                "[Gmail]/Sent Mail",
                vec!["\\HasNoChildren".to_string(), "\\Sent".to_string()],
                102,
            ),
        );
        mailboxes.insert(
            "[Gmail]/Drafts".to_string(),
            MockMailbox::new(
                "[Gmail]/Drafts",
                vec!["\\HasNoChildren".to_string(), "\\Drafts".to_string()],
                103,
            ),
        );
        Self {
            capabilities: vec![
                "IMAP4rev1".to_string(),
                "IDLE".to_string(),
                "UIDPLUS".to_string(),
                "MOVE".to_string(),
                "CONDSTORE".to_string(),
                "SPECIAL-USE".to_string(),
                "X-GM-EXT-1".to_string(),
                "AUTH=XOAUTH2".to_string(),
                "AUTH=PLAIN".to_string(),
            ],
            mailboxes,
            expected_user: None,
            expected_password: None,
            rejected_error: None,
            fail_next_select: None,
            fail_store_or_move: VecDeque::new(),
            recorded_commands: Vec::new(),
            command_stalls: VecDeque::new(),
            next_gmail_id: 1_000_000_000,
        }
    }

    /// Standard/iCloud-like capabilities (`QRESYNC`, `CONDSTORE`, `IDLE`, `UIDPLUS`, no `X-GM-EXT-1`, no `MOVE`).
    pub fn icloud() -> Self {
        let mut mailboxes = BTreeMap::new();
        for (path, attrs, uv) in [
            ("INBOX", vec!["\\HasNoChildren"], 200),
            ("Sent Messages", vec!["\\HasNoChildren", "\\Sent"], 201),
            ("Drafts", vec!["\\HasNoChildren", "\\Drafts"], 202),
            ("Archive", vec!["\\HasNoChildren", "\\Archive"], 203),
            ("Deleted Messages", vec!["\\HasNoChildren", "\\Trash"], 204),
        ] {
            mailboxes.insert(
                path.to_string(),
                MockMailbox::new(path, attrs.into_iter().map(String::from).collect(), uv),
            );
        }
        Self {
            capabilities: vec![
                "IMAP4rev1".to_string(),
                "IDLE".to_string(),
                "UIDPLUS".to_string(),
                "CONDSTORE".to_string(),
                "QRESYNC".to_string(),
                "ENABLE".to_string(),
                "SPECIAL-USE".to_string(),
                "AUTH=PLAIN".to_string(),
            ],
            mailboxes,
            expected_user: None,
            expected_password: None,
            rejected_error: None,
            fail_next_select: None,
            fail_store_or_move: VecDeque::new(),
            recorded_commands: Vec::new(),
            command_stalls: VecDeque::new(),
            next_gmail_id: 2_000_000_000,
        }
    }

    /// Generic folder-only IMAP server without `SPECIAL-USE` or `X-GM-EXT-1`, supporting `MOVE` + `UIDPLUS`.
    pub fn generic_imap() -> Self {
        let mut mailboxes = BTreeMap::new();
        for (path, uv) in [
            ("INBOX", 300),
            ("Sent", 301),
            ("Archive", 302),
            ("Trash", 303),
            ("Work", 304),
        ] {
            mailboxes.insert(
                path.to_string(),
                MockMailbox::new(path, vec!["\\HasNoChildren".to_string()], uv),
            );
        }
        Self {
            capabilities: vec![
                "IMAP4rev1".to_string(),
                "IDLE".to_string(),
                "UIDPLUS".to_string(),
                "MOVE".to_string(),
                "CONDSTORE".to_string(),
                "AUTH=PLAIN".to_string(),
            ],
            mailboxes,
            expected_user: None,
            expected_password: None,
            rejected_error: None,
            fail_next_select: None,
            fail_store_or_move: VecDeque::new(),
            recorded_commands: Vec::new(),
            command_stalls: VecDeque::new(),
            next_gmail_id: 3_000_000_000,
        }
    }
}

/// An in-process TCP mock IMAP server for deterministic protocol and sync testing.
pub struct MockImapServer {
    addr: SocketAddr,
    state: Arc<Mutex<MockImapState>>,
    notify_tx: broadcast::Sender<IdlePush>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for MockImapServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl MockImapServer {
    /// Starts a Gmail-configured mock IMAP server bound to `127.0.0.1:0`.
    pub async fn start_gmail() -> std::io::Result<Self> {
        Self::start_with_state(MockImapState::gmail()).await
    }

    /// Starts an iCloud/generic-configured mock IMAP server bound to `127.0.0.1:0`.
    pub async fn start_icloud() -> std::io::Result<Self> {
        Self::start_with_state(MockImapState::icloud()).await
    }

    /// Starts a generic folder-only mock IMAP server (no `SPECIAL-USE`, with `MOVE`) bound to `127.0.0.1:0`.
    pub async fn start_generic_imap() -> std::io::Result<Self> {
        Self::start_with_state(MockImapState::generic_imap()).await
    }

    /// Starts a mock IMAP server with custom initial state.
    pub async fn start_with_state(initial: MockImapState) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(initial));
        let (notify_tx, _) = broadcast::channel(128);
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel();

        let accept_state = Arc::clone(&state);
        let accept_notify = notify_tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    res = listener.accept() => {
                        let Ok((stream, _)) = res else { break; };
                        let st = Arc::clone(&accept_state);
                        let ntx = accept_notify.clone();
                        tokio::spawn(async move {
                            let _ = handle_connection(stream, st, ntx).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            state,
            notify_tx,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Returns a copy of all IMAP command lines received by the server so far.
    pub async fn recorded_commands(&self) -> Vec<String> {
        self.state.lock().await.recorded_commands.clone()
    }

    /// Configures a forced authentication failure message (or `None` to clear).
    pub async fn set_auth_error(&self, error: Option<String>) {
        self.state.lock().await.rejected_error = error;
    }

    /// Configures expected username and password for `LOGIN` checks.
    pub async fn set_expected_credentials(&self, user: Option<String>, password: Option<String>) {
        let mut st = self.state.lock().await;
        st.expected_user = user;
        st.expected_password = password;
    }

    /// Forces the next `SELECT`/`EXAMINE` command to fail with `NO`.
    pub async fn fail_next_select(&self, reason: Option<String>) {
        self.state.lock().await.fail_next_select = reason;
    }

    /// Creates or updates a mailbox with explicit IMAP attributes.
    pub async fn add_mailbox(&self, path: &str, attributes: Vec<String>) {
        let mut st = self.state.lock().await;
        let uv = (st.mailboxes.len() as u32 + 1) * 100;
        st.mailboxes
            .insert(path.to_string(), MockMailbox::new(path, attributes, uv));
    }

    /// Returns a snapshot of all messages currently stored in `mailbox`, ordered by UID.
    pub async fn mailbox_messages(&self, mailbox: &str) -> Vec<MockMessage> {
        self.state
            .lock()
            .await
            .mailboxes
            .get(mailbox)
            .map(|mb| mb.messages.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Queues faults applied sequentially to subsequent `UID STORE`, `UID MOVE`, or `UID COPY` calls.
    pub async fn queue_store_or_move_faults(&self, faults: Vec<MockFault>) {
        let mut st = self.state.lock().await;
        st.fail_store_or_move.extend(faults);
    }

    /// Stalls the next IMAP command matching `command_prefix` (case-insensitive, e.g. `"UID FETCH"`
    /// or `"EXAMINE"`). Returns `(stalled_rx, release_tx)`: `stalled_rx` fires once the server
    /// receives the matching command, and the connection waits on `release_tx` before replying.
    pub async fn stall_next_command(
        &self,
        command_prefix: &str,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (stalled_tx, stalled_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        self.state
            .lock()
            .await
            .command_stalls
            .push_back(CommandStall {
                prefix_upper: command_prefix.trim().to_ascii_uppercase(),
                stalled_tx,
                release_rx,
            });
        (stalled_rx, release_tx)
    }

    /// Returns a snapshot of the stored message in `mailbox` at `uid`, if present.
    pub async fn message_snapshot(&self, mailbox: &str, uid: u32) -> Option<MockMessage> {
        self.state
            .lock()
            .await
            .mailboxes
            .get(mailbox)
            .and_then(|mb| mb.messages.get(&uid).cloned())
    }

    /// Returns sorted UIDs currently stored in `mailbox`.
    pub async fn mailbox_uids(&self, mailbox: &str) -> Vec<u32> {
        self.state
            .lock()
            .await
            .mailboxes
            .get(mailbox)
            .map(|mb| mb.messages.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Adds a message into `mailbox` (assigning UID if 0) and notifies active `IDLE` watchers.
    pub async fn deliver_message(
        &self,
        mailbox: &str,
        raw: Vec<u8>,
        flags: Vec<String>,
        labels: Vec<String>,
        gmail_thr_id: Option<u64>,
        internal_date_ms: i64,
    ) -> u32 {
        let mut st = self.state.lock().await;
        st.next_gmail_id += 1;
        let msg_id = st.next_gmail_id;
        let thr_id = gmail_thr_id.unwrap_or(msg_id + 10_000);
        let mb = st
            .mailboxes
            .entry(mailbox.to_string())
            .or_insert_with(|| MockMailbox::new(mailbox, vec!["\\HasNoChildren".to_string()], 500));
        let uid = mb.uid_next;
        mb.uid_next += 1;
        mb.highest_modseq += 1;
        let modseq = mb.highest_modseq;
        mb.messages.insert(
            uid,
            MockMessage {
                uid,
                modseq,
                gmail_msg_id: msg_id,
                gmail_thr_id: thr_id,
                flags,
                labels,
                internal_date_ms,
                raw,
            },
        );
        let count = mb.messages.len();
        drop(st);
        let _ = self.notify_tx.send(IdlePush::Exists {
            mailbox: mailbox.to_string(),
            count,
        });
        uid
    }

    /// Updates flags and/or labels for an existing UID and notifies `IDLE` watchers.
    pub async fn update_flags(
        &self,
        mailbox: &str,
        uid: u32,
        flags: Vec<String>,
        labels: Option<Vec<String>>,
    ) {
        let mut st = self.state.lock().await;
        let Some(mb) = st.mailboxes.get_mut(mailbox) else {
            return;
        };
        mb.highest_modseq += 1;
        let modseq = mb.highest_modseq;
        let seq = mb
            .messages
            .keys()
            .position(|&k| k == uid)
            .map(|p| (p + 1) as u32)
            .unwrap_or(1);
        let Some(msg) = mb.messages.get_mut(&uid) else {
            return;
        };
        msg.flags = flags.clone();
        if let Some(lbls) = labels {
            msg.labels = lbls;
        }
        msg.modseq = modseq;
        let out_labels = msg.labels.clone();
        drop(st);
        let _ = self.notify_tx.send(IdlePush::Flags {
            mailbox: mailbox.to_string(),
            seq,
            uid,
            flags,
            labels: out_labels,
            modseq,
        });
    }

    /// Removes `uid` from `mailbox`, bumps `HIGHESTMODSEQ`, and notifies `IDLE` watchers.
    pub async fn expunge_uid(&self, mailbox: &str, uid: u32) {
        let mut st = self.state.lock().await;
        let Some(mb) = st.mailboxes.get_mut(mailbox) else {
            return;
        };
        let seq = mb
            .messages
            .keys()
            .position(|&k| k == uid)
            .map(|p| (p + 1) as u32);
        if mb.messages.remove(&uid).is_some() {
            mb.highest_modseq += 1;
            let modseq = mb.highest_modseq;
            mb.vanished_since.push((modseq, uid));
            drop(st);
            if let Some(seq) = seq {
                let _ = self.notify_tx.send(IdlePush::Expunge {
                    mailbox: mailbox.to_string(),
                    seq,
                    uid,
                });
            }
        }
    }
}

async fn handle_connection(
    stream: TcpStream,
    state: Arc<Mutex<MockImapState>>,
    notify_tx: broadcast::Sender<IdlePush>,
) -> std::io::Result<()> {
    let (reader_half, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader_half);

    let caps_line = {
        let st = state.lock().await;
        st.capabilities.join(" ")
    };
    writer
        .write_all(format!("* OK [CAPABILITY {caps_line}] Normie Mock IMAP ready\r\n").as_bytes())
        .await?;
    writer.flush().await?;

    let mut selected_mailbox: Option<String> = None;
    let mut qresync_enabled = false;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        state
            .lock()
            .await
            .recorded_commands
            .push(trimmed.to_string());

        let Some((tag, rest)) = trimmed.split_once(' ') else {
            continue;
        };
        let matching_stall = {
            let mut st = state.lock().await;
            let rest_upper = rest.to_ascii_uppercase();
            if let Some(pos) = st
                .command_stalls
                .iter()
                .position(|s| rest_upper.starts_with(&s.prefix_upper))
            {
                st.command_stalls.remove(pos)
            } else {
                None
            }
        };
        if let Some(stall) = matching_stall {
            let _ = stall.stalled_tx.send(());
            let _ = stall.release_rx.await;
        }
        let (cmd, args) = match rest.split_once(' ') {
            Some((c, a)) => (c.to_ascii_uppercase(), a.trim()),
            None => (rest.to_ascii_uppercase(), ""),
        };

        if cmd == "UID" {
            let (subcmd, subargs) = match args.split_once(' ') {
                Some((c, a)) => (c.to_ascii_uppercase(), a.trim()),
                None => (args.to_ascii_uppercase(), ""),
            };
            match subcmd.as_str() {
                "SEARCH" => {
                    handle_uid_search(
                        tag,
                        subargs,
                        selected_mailbox.as_deref(),
                        &state,
                        &mut writer,
                    )
                    .await?;
                }
                "FETCH" => {
                    handle_uid_fetch(
                        tag,
                        subargs,
                        selected_mailbox.as_deref(),
                        qresync_enabled,
                        &state,
                        &mut writer,
                    )
                    .await?;
                }
                "STORE" => {
                    if take_and_apply_fault(tag, &state, &mut writer).await? {
                        continue;
                    }
                    handle_uid_store(
                        tag,
                        subargs,
                        selected_mailbox.as_deref(),
                        &state,
                        &notify_tx,
                        &mut writer,
                    )
                    .await?;
                }
                "MOVE" => {
                    if take_and_apply_fault(tag, &state, &mut writer).await? {
                        continue;
                    }
                    handle_uid_move(
                        tag,
                        subargs,
                        selected_mailbox.as_deref(),
                        &state,
                        &mut writer,
                    )
                    .await?;
                }
                "COPY" => {
                    if take_and_apply_fault(tag, &state, &mut writer).await? {
                        continue;
                    }
                    handle_uid_copy(
                        tag,
                        subargs,
                        selected_mailbox.as_deref(),
                        &state,
                        &mut writer,
                    )
                    .await?;
                }
                "EXPUNGE" => {
                    handle_uid_expunge(
                        tag,
                        subargs,
                        selected_mailbox.as_deref(),
                        &state,
                        &mut writer,
                    )
                    .await?;
                }
                _ => {
                    writer
                        .write_all(format!("{tag} BAD unknown UID command {subcmd}\r\n").as_bytes())
                        .await?;
                }
            }
            writer.flush().await?;
            continue;
        }

        match cmd.as_str() {
            "CAPABILITY" => {
                let caps = state.lock().await.capabilities.join(" ");
                writer
                    .write_all(
                        format!("* CAPABILITY {caps}\r\n{tag} OK CAPABILITY completed\r\n")
                            .as_bytes(),
                    )
                    .await?;
            }
            "NOOP" => {
                writer
                    .write_all(format!("{tag} OK NOOP completed\r\n").as_bytes())
                    .await?;
            }
            "LOGOUT" => {
                writer
                    .write_all(
                        format!(
                            "* BYE Normie Mock IMAP logging out\r\n{tag} OK LOGOUT completed\r\n"
                        )
                        .as_bytes(),
                    )
                    .await?;
                writer.flush().await?;
                break;
            }
            "LOGIN" => {
                let st = state.lock().await;
                if let Some(err) = &st.rejected_error {
                    writer
                        .write_all(format!("{tag} NO [AUTHENTICATIONFAILED] {err}\r\n").as_bytes())
                        .await?;
                } else if st.expected_user.is_some() || st.expected_password.is_some() {
                    let parsed = parse_login_args(args);
                    let user_ok = match (&st.expected_user, &parsed) {
                        (Some(exp), Some((got, _))) => got == exp,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    let pass_ok = match (&st.expected_password, &parsed) {
                        (Some(exp), Some((_, got))) => got == exp,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if user_ok && pass_ok {
                        let caps = st.capabilities.join(" ");
                        writer
                            .write_all(
                                format!("{tag} OK [CAPABILITY {caps}] Logged in\r\n").as_bytes(),
                            )
                            .await?;
                    } else {
                        writer
                            .write_all(
                                format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n")
                                    .as_bytes(),
                            )
                            .await?;
                    }
                } else {
                    let caps = st.capabilities.join(" ");
                    writer
                        .write_all(format!("{tag} OK [CAPABILITY {caps}] Logged in\r\n").as_bytes())
                        .await?;
                }
            }
            "AUTHENTICATE" => {
                writer.write_all(b"+ \r\n").await?;
                writer.flush().await?;
                let mut auth_line = String::new();
                if reader.read_line(&mut auth_line).await? == 0 {
                    break;
                }
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(auth_line.trim())
                    .unwrap_or_default();
                let st = state.lock().await;
                if let Some(err) = &st.rejected_error {
                    writer
                        .write_all(format!("{tag} NO [AUTHENTICATIONFAILED] {err}\r\n").as_bytes())
                        .await?;
                } else if args.eq_ignore_ascii_case("XOAUTH2")
                    && !decoded.windows(12).any(|w| w == b"auth=Bearer ")
                {
                    writer
                        .write_all(
                            format!("{tag} NO [AUTHENTICATIONFAILED] missing Bearer token\r\n")
                                .as_bytes(),
                        )
                        .await?;
                } else {
                    let caps = st.capabilities.join(" ");
                    writer
                        .write_all(
                            format!("{tag} OK [CAPABILITY {caps}] Authenticated\r\n").as_bytes(),
                        )
                        .await?;
                }
            }
            "ENABLE" => {
                let requested: Vec<String> = args
                    .split_whitespace()
                    .map(|s| s.to_ascii_uppercase())
                    .collect();
                let st = state.lock().await;
                let enabled: Vec<String> = requested
                    .into_iter()
                    .filter(|cap| st.capabilities.iter().any(|c| c.eq_ignore_ascii_case(cap)))
                    .collect();
                if enabled.iter().any(|c| c == "QRESYNC") {
                    qresync_enabled = true;
                }
                writer
                    .write_all(
                        format!(
                            "* ENABLED {}\r\n{tag} OK ENABLE completed\r\n",
                            enabled.join(" ")
                        )
                        .as_bytes(),
                    )
                    .await?;
            }
            "LIST" => {
                let st = state.lock().await;
                for mb in st.mailboxes.values() {
                    let attrs = mb.attributes.join(" ");
                    let encoded = utf7_imap::encode_utf7_imap(mb.path.clone());
                    writer
                        .write_all(
                            format!("* LIST ({attrs}) \"/\" \"{}\"\r\n", escape_quoted(&encoded))
                                .as_bytes(),
                        )
                        .await?;
                }
                writer
                    .write_all(format!("{tag} OK LIST completed\r\n").as_bytes())
                    .await?;
            }
            "CREATE" => {
                let mbox_name = decode_mailbox_arg(args);
                let mut st = state.lock().await;
                let uv = (st.mailboxes.len() as u32 + 1) * 100;
                st.mailboxes.entry(mbox_name.clone()).or_insert_with(|| {
                    MockMailbox::new(mbox_name, vec!["\\HasNoChildren".to_string()], uv)
                });
                writer
                    .write_all(format!("{tag} OK CREATE completed\r\n").as_bytes())
                    .await?;
            }
            "SELECT" | "EXAMINE" => {
                let (mbox_name, condstore) = parse_select_args(args);
                let mut st = state.lock().await;
                if let Some(err) = st.fail_next_select.take() {
                    writer
                        .write_all(format!("{tag} NO {err}\r\n").as_bytes())
                        .await?;
                    writer.flush().await?;
                    continue;
                }
                let Some(mb) = st.mailboxes.get(&mbox_name) else {
                    writer
                        .write_all(
                            format!("{tag} NO [NONEXISTENT] Unknown mailbox {mbox_name}\r\n")
                                .as_bytes(),
                        )
                        .await?;
                    writer.flush().await?;
                    continue;
                };
                let exists = mb.messages.len();
                let uv = mb.uid_validity;
                let unext = mb.uid_next;
                let hms = mb.highest_modseq;
                selected_mailbox = Some(mbox_name);
                let ro = if cmd == "EXAMINE" {
                    "READ-ONLY"
                } else {
                    "READ-WRITE"
                };
                let _ = condstore;
                writer
                    .write_all(
                        format!(
                            "* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft)\r\n\
                             * OK [PERMANENTFLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft \\*)] Flags permitted\r\n\
                             * {exists} EXISTS\r\n\
                             * 0 RECENT\r\n\
                             * OK [UIDVALIDITY {uv}] UIDs valid\r\n\
                             * OK [UIDNEXT {unext}] Predicted next UID\r\n\
                             * OK [HIGHESTMODSEQ {hms}] Highest\r\n\
                             {tag} OK [{ro}] {cmd} completed\r\n"
                        )
                        .as_bytes(),
                    )
                    .await?;
            }
            "CLOSE" => {
                selected_mailbox = None;
                writer
                    .write_all(format!("{tag} OK CLOSE completed\r\n").as_bytes())
                    .await?;
            }
            "EXPUNGE" => {
                handle_uid_expunge(tag, "1:*", selected_mailbox.as_deref(), &state, &mut writer)
                    .await?;
            }
            "APPEND" => {
                handle_append(tag, args, &state, &mut reader, &mut writer).await?;
            }
            "IDLE" => {
                writer.write_all(b"+ idling\r\n").await?;
                writer.flush().await?;
                let mut rx = notify_tx.subscribe();
                let mut idle_line = String::new();
                loop {
                    idle_line.clear();
                    tokio::select! {
                        n = reader.read_line(&mut idle_line) => {
                            let n = n?;
                            if n == 0 {
                                return Ok(());
                            }
                            if idle_line.trim().eq_ignore_ascii_case("DONE") {
                                state.lock().await.recorded_commands.push("DONE".to_string());
                                writer.write_all(format!("{tag} OK IDLE terminated\r\n").as_bytes()).await?;
                                break;
                            }
                        }
                        ev = rx.recv() => {
                            if let Ok(push) = ev
                                && let Some(sel) = selected_mailbox.as_deref()
                            {
                                match push {
                                    IdlePush::Exists { mailbox, count } if mailbox == sel => {
                                        writer.write_all(format!("* {count} EXISTS\r\n").as_bytes()).await?;
                                        writer.flush().await?;
                                    }
                                    IdlePush::Flags { mailbox, seq, uid, flags, labels, modseq } if mailbox == sel => {
                                        let fl = flags.join(" ");
                                        let has_gm = state.lock().await.capabilities.iter().any(|c| c == "X-GM-EXT-1");
                                        let line = if has_gm {
                                            let lb = labels.iter().map(|l| format_label(l)).collect::<Vec<_>>().join(" ");
                                            format!("* {seq} FETCH (UID {uid} FLAGS ({fl}) X-GM-LABELS ({lb}) MODSEQ ({modseq}))\r\n")
                                        } else {
                                            format!("* {seq} FETCH (UID {uid} FLAGS ({fl}) MODSEQ ({modseq}))\r\n")
                                        };
                                        writer.write_all(line.as_bytes()).await?;
                                        writer.flush().await?;
                                    }
                                    IdlePush::Expunge { mailbox, seq, uid } if mailbox == sel => {
                                        let line = if qresync_enabled {
                                            format!("* VANISHED {uid}\r\n")
                                        } else {
                                            format!("* {seq} EXPUNGE\r\n")
                                        };
                                        writer.write_all(line.as_bytes()).await?;
                                        writer.flush().await?;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            _ => {
                writer
                    .write_all(format!("{tag} BAD unsupported command {cmd}\r\n").as_bytes())
                    .await?;
            }
        }
        writer.flush().await?;
    }

    Ok(())
}

async fn take_and_apply_fault(
    tag: &str,
    state: &Arc<Mutex<MockImapState>>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<bool> {
    let Some(fault) = state.lock().await.fail_store_or_move.pop_front() else {
        return Ok(false);
    };
    match fault {
        MockFault::Reject(msg) => {
            writer
                .write_all(format!("{tag} NO {msg}\r\n").as_bytes())
                .await?;
            writer.flush().await?;
            Ok(true)
        }
        MockFault::DropConnection => {
            let _ = writer.shutdown().await;
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "simulated connection drop",
            ))
        }
    }
}

async fn handle_append(
    tag: &str,
    args: &str,
    state: &Arc<Mutex<MockImapState>>,
    reader: &mut BufReader<OwnedReadHalf>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<()> {
    let Some(brace_start) = args.rfind('{') else {
        writer
            .write_all(format!("{tag} BAD missing literal length\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let len_str = args[brace_start + 1..].trim().trim_end_matches('}');
    let len: usize = len_str.parse().unwrap_or(0);
    let prefix = args[..brace_start].trim();
    let (mbox_raw, flags) = if let Some(paren_idx) = prefix.find('(') {
        let m = prefix[..paren_idx].trim();
        let f_str = prefix[paren_idx + 1..].trim().trim_end_matches(')');
        let flags: Vec<String> = f_str.split_whitespace().map(String::from).collect();
        (m, flags)
    } else {
        (prefix, Vec::new())
    };
    let mbox = decode_mailbox_arg(mbox_raw);

    writer.write_all(b"+ Ready for literal data\r\n").await?;
    writer.flush().await?;

    let mut raw = vec![0u8; len];
    reader.read_exact(&mut raw).await?;
    let mut crlf = String::new();
    let _ = reader.read_line(&mut crlf).await?;

    let mut st = state.lock().await;
    st.next_gmail_id += 1;
    let msg_id = st.next_gmail_id;
    let Some(mb) = st.mailboxes.get_mut(&mbox) else {
        writer
            .write_all(format!("{tag} NO [TRYCREATE] No such mailbox\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let uid = mb.uid_next;
    mb.uid_next += 1;
    mb.highest_modseq += 1;
    let modseq = mb.highest_modseq;
    let uv = mb.uid_validity;
    mb.messages.insert(
        uid,
        MockMessage {
            uid,
            modseq,
            gmail_msg_id: msg_id,
            gmail_thr_id: msg_id + 10_000,
            flags,
            labels: vec![],
            internal_date_ms: 1_700_000_000_000,
            raw,
        },
    );
    writer
        .write_all(format!("{tag} OK [APPENDUID {uv} {uid}] APPEND completed\r\n").as_bytes())
        .await?;
    Ok(())
}

async fn handle_uid_search(
    tag: &str,
    args: &str,
    selected: Option<&str>,
    state: &Arc<Mutex<MockImapState>>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<()> {
    let Some(mbox_name) = selected else {
        writer
            .write_all(format!("{tag} NO no mailbox selected\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let st = state.lock().await;
    let Some(mb) = st.mailboxes.get(mbox_name) else {
        writer
            .write_all(format!("{tag} NO mailbox missing\r\n").as_bytes())
            .await?;
        return Ok(());
    };

    let tokens = tokenize_imap(args);
    let mut uid_filter: Option<BTreeSet<u32>> = None;
    let mut since_ms: Option<i64> = None;
    let mut before_ms: Option<i64> = None;
    let mut header_msg_id: Option<String> = None;
    let mut gm_raw_query: Option<String> = None;
    let mut from_queries: Vec<String> = Vec::new();
    let mut to_queries: Vec<String> = Vec::new();
    let mut subject_queries: Vec<String> = Vec::new();
    let mut text_queries: Vec<String> = Vec::new();
    let mut want_seen: Option<bool> = None;
    let mut want_flagged: Option<bool> = None;

    let mut i = 0;
    while i < tokens.len() {
        let up = tokens[i].to_ascii_uppercase();
        match up.as_str() {
            "UID" if i + 1 < tokens.len() => {
                uid_filter = Some(parse_uid_set(&tokens[i + 1], mb.uid_next));
                i += 2;
            }
            "SINCE" if i + 1 < tokens.len() => {
                since_ms = parse_imap_date(&tokens[i + 1]);
                i += 2;
            }
            "BEFORE" if i + 1 < tokens.len() => {
                before_ms = parse_imap_date(&tokens[i + 1]);
                i += 2;
            }
            "HEADER" if i + 2 < tokens.len() => {
                if tokens[i + 1].eq_ignore_ascii_case("Message-ID") {
                    header_msg_id = Some(tokens[i + 2].clone());
                }
                i += 3;
            }
            "X-GM-RAW" if i + 1 < tokens.len() => {
                gm_raw_query = Some(tokens[i + 1].clone());
                i += 2;
            }
            "FROM" if i + 1 < tokens.len() => {
                from_queries.push(tokens[i + 1].to_ascii_lowercase());
                i += 2;
            }
            "TO" if i + 1 < tokens.len() => {
                to_queries.push(tokens[i + 1].to_ascii_lowercase());
                i += 2;
            }
            "SUBJECT" if i + 1 < tokens.len() => {
                subject_queries.push(tokens[i + 1].to_ascii_lowercase());
                i += 2;
            }
            "TEXT" if i + 1 < tokens.len() => {
                text_queries.push(tokens[i + 1].to_ascii_lowercase());
                i += 2;
            }
            "UNSEEN" => {
                want_seen = Some(false);
                i += 1;
            }
            "SEEN" => {
                want_seen = Some(true);
                i += 1;
            }
            "FLAGGED" => {
                want_flagged = Some(true);
                i += 1;
            }
            "UNFLAGGED" => {
                want_flagged = Some(false);
                i += 1;
            }
            "ALL" => {
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let gm_parsed = gm_raw_query.as_deref().map(parse_search_query);
    let mut hits = Vec::new();
    for (&uid, msg) in &mb.messages {
        if let Some(ref allowed) = uid_filter
            && !allowed.contains(&uid)
        {
            continue;
        }
        if let Some(since) = since_ms
            && msg.internal_date_ms < since
        {
            continue;
        }
        if let Some(before) = before_ms
            && msg.internal_date_ms >= before
        {
            continue;
        }
        if let Some(seen) = want_seen {
            let is_seen = msg.flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
            if is_seen != seen {
                continue;
            }
        }
        if let Some(flagged) = want_flagged {
            let is_flagged = msg
                .flags
                .iter()
                .any(|f| f.eq_ignore_ascii_case("\\Flagged"));
            if is_flagged != flagged {
                continue;
            }
        }
        if let Some(ref mid) = header_msg_id {
            let raw_str = String::from_utf8_lossy(&msg.raw);
            if !raw_str.contains(mid.as_str()) {
                continue;
            }
        }
        if let Some(ref parsed_gm) = gm_parsed
            && !matches_raw_message(
                mbox_name,
                &msg.raw,
                &msg.flags,
                &msg.labels,
                Some(msg.internal_date_ms),
                parsed_gm,
            )
        {
            continue;
        }

        let raw_lower = String::from_utf8_lossy(&msg.raw).to_ascii_lowercase();
        let parsed_headers = MessageParser::default().parse_headers(&msg.raw);
        let from_header = parsed_headers
            .as_ref()
            .and_then(|m| m.from())
            .map(|l| {
                l.mailboxes()
                    .map(|mb| format!("{} {}", mb.name().unwrap_or(""), mb.address().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        let to_header = parsed_headers
            .as_ref()
            .and_then(|m| m.to())
            .map(|l| {
                l.mailboxes()
                    .map(|mb| format!("{} {}", mb.name().unwrap_or(""), mb.address().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        let subj_header = parsed_headers
            .as_ref()
            .and_then(|m| m.subject())
            .unwrap_or("")
            .to_ascii_lowercase();

        if !from_queries
            .iter()
            .all(|q| from_header.contains(q.as_str()))
        {
            continue;
        }
        if !to_queries.iter().all(|q| to_header.contains(q.as_str())) {
            continue;
        }
        if !subject_queries
            .iter()
            .all(|q| subj_header.contains(q.as_str()))
        {
            continue;
        }
        if !text_queries.iter().all(|q| raw_lower.contains(q.as_str())) {
            continue;
        }

        hits.push(uid.to_string());
    }

    let search_line = if hits.is_empty() {
        "* SEARCH\r\n".to_string()
    } else {
        format!("* SEARCH {}\r\n", hits.join(" "))
    };
    writer.write_all(search_line.as_bytes()).await?;
    writer
        .write_all(format!("{tag} OK UID SEARCH completed\r\n").as_bytes())
        .await?;
    Ok(())
}

async fn handle_uid_fetch(
    tag: &str,
    args: &str,
    selected: Option<&str>,
    qresync_enabled: bool,
    state: &Arc<Mutex<MockImapState>>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<()> {
    let Some(mbox_name) = selected else {
        writer
            .write_all(format!("{tag} NO no mailbox selected\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let st = state.lock().await;
    let Some(mb) = st.mailboxes.get(mbox_name) else {
        writer
            .write_all(format!("{tag} NO mailbox missing\r\n").as_bytes())
            .await?;
        return Ok(());
    };

    let (uid_set_str, query_part) = args.split_once(' ').unwrap_or((args, ""));
    let wanted_uids = parse_uid_set(uid_set_str, mb.uid_next);
    let upper_query = query_part.to_ascii_uppercase();

    let changedsince = extract_changedsince(&upper_query);
    let want_vanished = qresync_enabled && upper_query.contains("VANISHED");
    let want_flags = upper_query.contains("FLAGS");
    let want_modseq = upper_query.contains("MODSEQ") || changedsince.is_some();
    let want_internaldate = upper_query.contains("INTERNALDATE");
    let want_envelope = upper_query.contains("ENVELOPE");
    let want_labels = upper_query.contains("X-GM-LABELS");
    let want_thrid = upper_query.contains("X-GM-THRID");
    let want_msgid = upper_query.contains("X-GM-MSGID");
    let want_body_full = upper_query.contains("BODY.PEEK[]") || upper_query.contains("BODY[]");
    let want_header_fields = extract_header_fields(&upper_query);

    if want_vanished && let Some(since_modseq) = changedsince {
        let vanished_uids: Vec<String> = mb
            .vanished_since
            .iter()
            .filter(|(m, _)| *m > since_modseq)
            .map(|(_, u)| u.to_string())
            .collect();
        if !vanished_uids.is_empty() {
            writer
                .write_all(
                    format!("* VANISHED (EARLIER) {}\r\n", vanished_uids.join(",")).as_bytes(),
                )
                .await?;
        }
    }

    for (idx, (&uid, msg)) in mb.messages.iter().enumerate() {
        if !wanted_uids.contains(&uid) {
            continue;
        }
        if let Some(since_ms) = changedsince
            && msg.modseq <= since_ms
        {
            continue;
        }
        let seq = idx + 1;
        let mut attrs: Vec<Vec<u8>> = Vec::new();
        attrs.push(format!("UID {uid}").into_bytes());
        if want_flags {
            attrs.push(format!("FLAGS ({})", msg.flags.join(" ")).into_bytes());
        }
        if want_modseq {
            attrs.push(format!("MODSEQ ({})", msg.modseq).into_bytes());
        }
        if want_internaldate {
            let dt = DateTime::<Utc>::from_timestamp_millis(msg.internal_date_ms)
                .unwrap_or_else(|| Utc.timestamp_millis_opt(0).unwrap());
            let formatted = dt.format("%d-%b-%Y %H:%M:%S +0000");
            attrs.push(format!("INTERNALDATE \"{formatted}\"").into_bytes());
        }
        if want_envelope {
            attrs.push(build_envelope_attr(&msg.raw).into_bytes());
        }
        if want_labels {
            let formatted: Vec<String> = msg.labels.iter().map(|l| format_label(l)).collect();
            attrs.push(format!("X-GM-LABELS ({})", formatted.join(" ")).into_bytes());
        }
        if want_thrid {
            attrs.push(format!("X-GM-THRID {}", msg.gmail_thr_id).into_bytes());
        }
        if want_msgid {
            attrs.push(format!("X-GM-MSGID {}", msg.gmail_msg_id).into_bytes());
        }
        if let Some(ref field_list) = want_header_fields {
            let hdr_bytes = extract_raw_header_block(&msg.raw);
            let mut item = format!(
                "BODY[HEADER.FIELDS ({field_list})] {{{}}}\r\n",
                hdr_bytes.len()
            )
            .into_bytes();
            item.extend_from_slice(&hdr_bytes);
            attrs.push(item);
        }
        if want_body_full {
            let mut item = format!("BODY[] {{{}}}\r\n", msg.raw.len()).into_bytes();
            item.extend_from_slice(&msg.raw);
            attrs.push(item);
        }

        writer
            .write_all(format!("* {seq} FETCH (").as_bytes())
            .await?;
        for (i, attr) in attrs.iter().enumerate() {
            if i > 0 {
                writer.write_all(b" ").await?;
            }
            writer.write_all(attr).await?;
        }
        writer.write_all(b")\r\n").await?;
    }

    writer
        .write_all(format!("{tag} OK UID FETCH completed\r\n").as_bytes())
        .await?;
    Ok(())
}

async fn handle_uid_store(
    tag: &str,
    args: &str,
    selected: Option<&str>,
    state: &Arc<Mutex<MockImapState>>,
    notify_tx: &broadcast::Sender<IdlePush>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<()> {
    let Some(mbox_name) = selected else {
        writer
            .write_all(format!("{tag} NO no mailbox selected\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let Some((uid_set_str, rest)) = args.split_once(' ') else {
        writer
            .write_all(format!("{tag} BAD malformed UID STORE\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let (item_name, values_part) = rest.trim().split_once(' ').unwrap_or((rest.trim(), "()"));
    let item_upper = item_name.to_ascii_uppercase();
    let is_labels = item_upper.contains("X-GM-LABELS");
    let is_add = item_upper.starts_with('+');
    let is_remove = item_upper.starts_with('-');
    let silent = item_upper.contains(".SILENT");
    let inner = values_part
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')');
    let mut items = tokenize_imap(inner);
    if is_labels {
        for item in &mut items {
            if !item.starts_with('\\') {
                *item = normie_core::domain::decode_gmail_label(item);
            }
        }
    }

    let mut st = state.lock().await;
    let Some(mb) = st.mailboxes.get_mut(mbox_name) else {
        writer
            .write_all(format!("{tag} NO mailbox missing\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let wanted = parse_uid_set(uid_set_str, mb.uid_next);
    let mut pushes = Vec::new();
    for (idx, (&uid, msg)) in mb.messages.iter_mut().enumerate() {
        if !wanted.contains(&uid) {
            continue;
        }
        mb.highest_modseq += 1;
        msg.modseq = mb.highest_modseq;
        let target = if is_labels {
            &mut msg.labels
        } else {
            &mut msg.flags
        };
        if is_add {
            for val in &items {
                if !target.contains(val) {
                    target.push(val.clone());
                }
            }
        } else if is_remove {
            target.retain(|v| !items.contains(v));
        } else {
            *target = items.clone();
        }
        let seq = (idx + 1) as u32;
        if !silent {
            writer
                .write_all(
                    format!(
                        "* {seq} FETCH (UID {uid} FLAGS ({}) MODSEQ ({}))\r\n",
                        msg.flags.join(" "),
                        msg.modseq
                    )
                    .as_bytes(),
                )
                .await?;
        }
        pushes.push(IdlePush::Flags {
            mailbox: mbox_name.to_string(),
            seq,
            uid,
            flags: msg.flags.clone(),
            labels: msg.labels.clone(),
            modseq: msg.modseq,
        });
    }
    drop(st);
    for p in pushes {
        let _ = notify_tx.send(p);
    }
    writer
        .write_all(format!("{tag} OK UID STORE completed\r\n").as_bytes())
        .await?;
    Ok(())
}

async fn handle_uid_move(
    tag: &str,
    args: &str,
    selected: Option<&str>,
    state: &Arc<Mutex<MockImapState>>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<()> {
    let Some(src_name) = selected else {
        writer
            .write_all(format!("{tag} NO no mailbox selected\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let Some((uid_set_str, dst_raw)) = args.split_once(' ') else {
        writer
            .write_all(format!("{tag} BAD malformed UID MOVE\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let dst_name = decode_mailbox_arg(dst_raw);
    let mut st = state.lock().await;
    let Some(src_mb) = st.mailboxes.get(src_name) else {
        writer
            .write_all(format!("{tag} NO missing source\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    if !st.mailboxes.contains_key(&dst_name) {
        writer
            .write_all(format!("{tag} NO [TRYCREATE] missing dest\r\n").as_bytes())
            .await?;
        return Ok(());
    }
    let wanted = parse_uid_set(uid_set_str, src_mb.uid_next);
    let mut moved_msgs = Vec::new();
    let mut src_uids = Vec::new();
    let mut expunge_seqs = Vec::new();
    {
        let src_mut = st.mailboxes.get_mut(src_name).unwrap();
        let keys: Vec<u32> = src_mut.messages.keys().copied().collect();
        for (idx, uid) in keys.into_iter().enumerate() {
            if wanted.contains(&uid)
                && let Some(msg) = src_mut.messages.remove(&uid)
            {
                src_mut.highest_modseq += 1;
                src_mut.vanished_since.push((src_mut.highest_modseq, uid));
                src_uids.push(uid);
                expunge_seqs.push((idx + 1) as u32);
                moved_msgs.push(msg);
            }
        }
    }
    let dst_mut = st.mailboxes.get_mut(&dst_name).unwrap();
    let dst_uv = dst_mut.uid_validity;
    let mut dst_uids = Vec::new();
    for mut msg in moved_msgs {
        let new_uid = dst_mut.uid_next;
        dst_mut.uid_next += 1;
        dst_mut.highest_modseq += 1;
        msg.uid = new_uid;
        msg.modseq = dst_mut.highest_modseq;
        dst_uids.push(new_uid);
        dst_mut.messages.insert(new_uid, msg);
    }

    if !src_uids.is_empty() {
        let src_list = src_uids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let dst_list = dst_uids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        writer
            .write_all(format!("* OK [COPYUID {dst_uv} {src_list} {dst_list}]\r\n").as_bytes())
            .await?;
        for seq in expunge_seqs.into_iter().rev() {
            writer
                .write_all(format!("* {seq} EXPUNGE\r\n").as_bytes())
                .await?;
        }
    }
    writer
        .write_all(format!("{tag} OK Done\r\n").as_bytes())
        .await?;
    Ok(())
}

async fn handle_uid_copy(
    tag: &str,
    args: &str,
    selected: Option<&str>,
    state: &Arc<Mutex<MockImapState>>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<()> {
    let Some(src_name) = selected else {
        writer
            .write_all(format!("{tag} NO no mailbox selected\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let Some((uid_set_str, dst_raw)) = args.split_once(' ') else {
        writer
            .write_all(format!("{tag} BAD malformed UID COPY\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let dst_name = decode_mailbox_arg(dst_raw);
    let mut st = state.lock().await;
    let Some(src_mb) = st.mailboxes.get(src_name) else {
        writer
            .write_all(format!("{tag} NO missing source\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    if !st.mailboxes.contains_key(&dst_name) {
        writer
            .write_all(format!("{tag} NO [TRYCREATE] missing dest\r\n").as_bytes())
            .await?;
        return Ok(());
    }
    let wanted = parse_uid_set(uid_set_str, src_mb.uid_next);
    let copied: Vec<(u32, MockMessage)> = src_mb
        .messages
        .iter()
        .filter(|(uid, _)| wanted.contains(uid))
        .map(|(&uid, m)| (uid, m.clone()))
        .collect();
    let dst_mut = st.mailboxes.get_mut(&dst_name).unwrap();
    let dst_uv = dst_mut.uid_validity;
    let mut src_uids = Vec::new();
    let mut dst_uids = Vec::new();
    for (src_uid, mut msg) in copied {
        let new_uid = dst_mut.uid_next;
        dst_mut.uid_next += 1;
        dst_mut.highest_modseq += 1;
        msg.uid = new_uid;
        msg.modseq = dst_mut.highest_modseq;
        src_uids.push(src_uid.to_string());
        dst_uids.push(new_uid.to_string());
        dst_mut.messages.insert(new_uid, msg);
    }
    if src_uids.is_empty() {
        writer
            .write_all(format!("{tag} OK UID COPY completed\r\n").as_bytes())
            .await?;
    } else {
        writer
            .write_all(
                format!(
                    "{tag} OK [COPYUID {dst_uv} {} {}] UID COPY completed\r\n",
                    src_uids.join(","),
                    dst_uids.join(",")
                )
                .as_bytes(),
            )
            .await?;
    }
    Ok(())
}

async fn handle_uid_expunge(
    tag: &str,
    args: &str,
    selected: Option<&str>,
    state: &Arc<Mutex<MockImapState>>,
    writer: &mut OwnedWriteHalf,
) -> std::io::Result<()> {
    let Some(mbox_name) = selected else {
        writer
            .write_all(format!("{tag} NO no mailbox selected\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let mut st = state.lock().await;
    let Some(mb) = st.mailboxes.get_mut(mbox_name) else {
        writer
            .write_all(format!("{tag} NO missing mailbox\r\n").as_bytes())
            .await?;
        return Ok(());
    };
    let wanted = parse_uid_set(args, mb.uid_next);
    let keys: Vec<u32> = mb.messages.keys().copied().collect();
    let mut seqs = Vec::new();
    for (idx, uid) in keys.into_iter().enumerate() {
        if wanted.contains(&uid)
            && mb
                .messages
                .get(&uid)
                .is_some_and(|m| m.flags.iter().any(|f| f == "\\Deleted"))
        {
            mb.messages.remove(&uid);
            mb.highest_modseq += 1;
            mb.vanished_since.push((mb.highest_modseq, uid));
            seqs.push((idx + 1) as u32);
        }
    }
    for seq in seqs.into_iter().rev() {
        writer
            .write_all(format!("* {seq} EXPUNGE\r\n").as_bytes())
            .await?;
    }
    writer
        .write_all(format!("{tag} OK UID EXPUNGE completed\r\n").as_bytes())
        .await?;
    Ok(())
}

fn decode_mailbox_arg(raw: &str) -> String {
    let unquoted = raw
        .trim()
        .trim_matches('"')
        .replace("\\\"", "\"")
        .replace("\\\\", "\\");
    utf7_imap::decode_utf7_imap(unquoted)
}

fn escape_quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn is_imap_atom_char(b: u8) -> bool {
    b > 0x20 && b < 0x7f && !matches!(b, b'(' | b')' | b'{' | b'%' | b'*' | b'"' | b'\\' | b']')
}

fn format_label(label: &str) -> String {
    if label.starts_with('\\') {
        format!("\"{}\"", escape_quoted(label))
    } else {
        let encoded = utf7_imap::encode_utf7_imap(label.to_string());
        if !encoded.is_empty() && encoded.bytes().all(is_imap_atom_char) {
            encoded
        } else {
            format!("\"{}\"", escape_quoted(&encoded))
        }
    }
}

fn parse_imap_token(input: &str) -> Option<(String, &str)> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.char_indices();
        while let Some((idx, ch)) = chars.next() {
            if ch == '\\' {
                if let Some((_, next_ch)) = chars.next() {
                    out.push(next_ch);
                }
            } else if ch == '"' {
                return Some((out, &rest[idx + 1..]));
            } else {
                out.push(ch);
            }
        }
        None
    } else {
        let end = trimmed
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(trimmed.len());
        Some((trimmed[..end].to_string(), &trimmed[end..]))
    }
}

fn parse_login_args(args: &str) -> Option<(String, String)> {
    let (user, rest) = parse_imap_token(args)?;
    let (pass, _) = parse_imap_token(rest)?;
    Some((user, pass))
}

fn parse_select_args(args: &str) -> (String, bool) {
    let trimmed = args.trim();
    if let Some(idx) = trimmed.rfind(" (") {
        let mbox = decode_mailbox_arg(&trimmed[..idx]);
        let condstore = trimmed[idx..].to_ascii_uppercase().contains("CONDSTORE");
        (mbox, condstore)
    } else {
        (decode_mailbox_arg(trimmed), false)
    }
}

fn tokenize_imap(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut s = String::new();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    if let Some(esc) = chars.next() {
                        s.push(esc);
                    }
                } else if ch == '"' {
                    break;
                } else {
                    s.push(ch);
                }
            }
            tokens.push(s);
        } else {
            let mut s = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() {
                    break;
                }
                s.push(ch);
                chars.next();
            }
            tokens.push(s);
        }
    }
    tokens
}

fn parse_uid_set(spec: &str, uid_next: u32) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    let max_uid = uid_next.saturating_sub(1);
    for part in spec.trim().split(',') {
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once(':') {
            let start: u32 = if a == "*" {
                max_uid
            } else {
                a.parse().unwrap_or(1)
            };
            let end: u32 = if b == "*" {
                max_uid
            } else {
                b.parse().unwrap_or(max_uid)
            };
            let (lo, hi) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            for u in lo..=hi {
                out.insert(u);
            }
        } else if part == "*" {
            if max_uid > 0 {
                out.insert(max_uid);
            }
        } else if let Ok(u) = part.parse::<u32>() {
            out.insert(u);
        }
    }
    out
}

fn parse_imap_date(s: &str) -> Option<i64> {
    let clean = s.trim().trim_matches('"');
    let date = NaiveDate::parse_from_str(clean, "%d-%b-%Y").ok()?;
    let dt = date.and_hms_opt(0, 0, 0)?;
    Some(Utc.from_utc_datetime(&dt).timestamp_millis())
}

fn extract_changedsince(upper_query: &str) -> Option<u64> {
    let idx = upper_query.find("CHANGEDSINCE ")?;
    let rest = &upper_query[idx + "CHANGEDSINCE ".len()..];
    let num_str: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    num_str.parse().ok()
}

fn extract_header_fields(upper_query: &str) -> Option<String> {
    let key = "BODY.PEEK[HEADER.FIELDS (";
    let start = upper_query.find(key)? + key.len();
    let end = upper_query[start..].find(")]")?;
    Some(upper_query[start..start + end].to_string())
}

fn extract_raw_header_block(raw: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(raw);
    let end = text
        .find("\r\n\r\n")
        .map(|i| i + 4)
        .or_else(|| text.find("\n\n").map(|i| i + 2))
        .unwrap_or(raw.len());
    raw[..end].to_vec()
}

fn imap_nstring(s: Option<&str>) -> String {
    match s {
        Some(val) => format!("\"{}\"", escape_quoted(val)),
        None => "NIL".to_string(),
    }
}

fn format_env_addr(name: Option<&str>, address: Option<&str>) -> String {
    let Some(addr) = address else {
        return String::new();
    };
    let (mailbox, host) = addr.split_once('@').unwrap_or((addr, ""));
    format!(
        "({} NIL {} {})",
        imap_nstring(name),
        imap_nstring(Some(mailbox)),
        imap_nstring(Some(host))
    )
}

fn build_envelope_attr(raw: &[u8]) -> String {
    let msg = MessageParser::default().parse_headers(raw);
    let (date_str, subject, from_str, to_str, in_reply_to, message_id) = match msg {
        Some(ref m) => {
            let date_str = m
                .date()
                .and_then(|dt| DateTime::<Utc>::from_timestamp(dt.to_timestamp(), 0))
                .map(|dt| dt.format("%a, %d %b %Y %H:%M:%S +0000").to_string());
            let subj = m.subject().map(ToString::to_string);
            let from_list = m
                .from()
                .map(|l| {
                    let entries: String = l
                        .mailboxes()
                        .map(|mb| format_env_addr(mb.name(), mb.address()))
                        .collect();
                    if entries.is_empty() {
                        "NIL".to_string()
                    } else {
                        format!("({entries})")
                    }
                })
                .unwrap_or_else(|| "NIL".to_string());
            let to_list = m
                .to()
                .map(|l| {
                    let entries: String = l
                        .mailboxes()
                        .map(|mb| format_env_addr(mb.name(), mb.address()))
                        .collect();
                    if entries.is_empty() {
                        "NIL".to_string()
                    } else {
                        format!("({entries})")
                    }
                })
                .unwrap_or_else(|| "NIL".to_string());
            let irt = m
                .in_reply_to()
                .and_then(|l| l.iter().next())
                .map(|s| format!("<{}>", s.trim_matches(|c| c == '<' || c == '>')));
            let mid = m
                .message_id()
                .map(|s| format!("<{}>", s.trim_matches(|c| c == '<' || c == '>')));
            (date_str, subj, from_list, to_list, irt, mid)
        }
        None => (None, None, "NIL".to_string(), "NIL".to_string(), None, None),
    };

    format!(
        "ENVELOPE ({} {} {from_str} {from_str} {from_str} {to_str} NIL NIL {} {})",
        imap_nstring(date_str.as_deref()),
        imap_nstring(subject.as_deref()),
        imap_nstring(in_reply_to.as_deref()),
        imap_nstring(message_id.as_deref()),
    )
}
