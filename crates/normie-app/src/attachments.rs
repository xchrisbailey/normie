//! Attachment handling: safe filename sanitization, risky executable refusal,
//! quarantine marking, on-demand `MailProvider` fetch, Open, and Save.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use normie_core::domain::AttachmentPayload;
use normie_core::mime::{AttachmentContent, extract_attachment_content};
use normie_core::store::{Store, StoreError};
use normie_sync::provider::{MailProvider, SyncError};
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "ios"))]
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

static TEMP_SEQ: AtomicUsize = AtomicUsize::new(1);

const RISKY_EXTENSIONS: &[&str] = &[
    "app",
    "command",
    "tool",
    "sh",
    "bash",
    "zsh",
    "csh",
    "ksh",
    "fish",
    "pkg",
    "mpkg",
    "dmg",
    "scpt",
    "scptd",
    "applescript",
    "workflow",
    "action",
    "terminal",
    "jar",
    "jnlp",
    "exe",
    "msi",
    "bat",
    "cmd",
    "com",
    "ps1",
    "vbs",
    "js",
    "jse",
    "wsf",
    "py",
    "pl",
    "rb",
    "php",
    "dylib",
    "so",
    "kext",
    "plugin",
    "prefpane",
    "webloc",
    "inetloc",
    "fileloc",
    "url",
    "desktop",
    "scr",
    "lnk",
    "reg",
    "iso",
    "img",
];

/// Abstraction for opening an attachment file in the OS default application.
pub trait AttachmentOpener: Send + Sync {
    fn open_file(&self, path: &Path) -> Result<(), String>;
}

/// Maximum total attachment payload size per outgoing message (25 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

/// Abstraction for choosing one or more files to attach in the Composer.
pub trait AttachmentOpenChooser: Send + Sync {
    fn choose_open_paths(&self, default_dir: Option<&Path>) -> Result<Vec<PathBuf>, String>;
}

/// Abstraction for choosing a destination path when saving an attachment.
pub trait AttachmentSaveChooser: Send + Sync {
    fn choose_save_path(
        &self,
        suggested_filename: &str,
        default_dir: Option<&Path>,
    ) -> Result<Option<PathBuf>, String>;
}

/// Errors produced while resolving, opening, or saving an attachment.
#[derive(Debug)]
pub enum AttachmentError {
    Store(StoreError),
    Provider(SyncError),
    NotFound,
    RiskyFile(String),
    Io(std::io::Error),
    Opener(String),
    Chooser(String),
}

impl std::fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(e) => write!(f, "{e}"),
            Self::Provider(e) => write!(f, "{e}"),
            Self::NotFound => write!(f, "attachment is no longer available"),
            Self::RiskyFile(name) => write!(f, "\"{name}\" could run code"),
            Self::Io(e) => write!(f, "{e}"),
            Self::Opener(e) => write!(f, "{e}"),
            Self::Chooser(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for AttachmentError {}

impl From<StoreError> for AttachmentError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<SyncError> for AttachmentError {
    fn from(e: SyncError) -> Self {
        Self::Provider(e)
    }
}

impl From<std::io::Error> for AttachmentError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Sanitizes an untrusted attachment filename against path traversal and control chars.
///
/// Matches `safeFilename` in `src/main/attachments.ts`: strips directories across `/` and `\`,
/// replaces control characters and `:*?"<>|` with `_`, strips leading dots/whitespace, falls
/// back to `"attachment"`, and caps length at 120 characters while preserving up to 16 chars of extension.
pub fn safe_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c <= '\u{001f}'
                || c == '\u{007f}'
                || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end();
    let mut out = if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        trimmed.to_string()
    };

    if out.chars().count() > 120 {
        let ext = Path::new(&out)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let ext_truncated: String = ext.chars().take(16).collect();
        let stem_budget = 120usize.saturating_sub(ext_truncated.chars().count());
        let stem: String = out.chars().take(stem_budget).collect();
        out = format!("{stem}{ext_truncated}");
    }
    out
}

/// Returns `true` if `filename` has an executable/script extension that must never be auto-opened.
pub fn is_risky_filename(filename: &str) -> bool {
    let Some(ext) = Path::new(filename).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    RISKY_EXTENSIONS.contains(&lower.as_str())
}

/// Marks a downloaded attachment file with macOS `com.apple.quarantine` (best-effort).
pub fn quarantine_file(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let value = format!("0081;{secs:x};Normie;");
        let _ = Command::new("xattr")
            .args(["-w", "com.apple.quarantine", &value])
            .arg(path)
            .output();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
    }
}

/// C-ABI vtable registered by the Swift attachment presenter (`QLPreviewController` / `UIActivityViewController`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IosAttachmentOps {
    pub preview_file: unsafe extern "C" fn(path_utf8: *const std::ffi::c_char) -> bool,
    pub share_file: unsafe extern "C" fn(path_utf8: *const std::ffi::c_char) -> bool,
}

static REGISTERED_IOS_ATTACHMENT_OPS: Mutex<Option<IosAttachmentOps>> = Mutex::new(None);

/// Registers Swift `QLPreviewController` / `UIActivityViewController` hooks for iOS attachments.
pub fn register_ios_attachment_ops(ops: IosAttachmentOps) {
    *REGISTERED_IOS_ATTACHMENT_OPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ops);
}

#[allow(unsafe_code)]
pub fn ios_preview_file(path: &Path) -> Result<(), String> {
    let ops = *REGISTERED_IOS_ATTACHMENT_OPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(ops) = ops else {
        return Err("iOS attachment preview bridge is not registered".to_string());
    };
    let c_path = std::ffi::CString::new(path.to_string_lossy().as_ref())
        .map_err(|_| "attachment path contains interior NUL".to_string())?;
    // SAFETY: `c_path` is a valid NUL-terminated UTF-8 C string for the duration of the call.
    let ok = unsafe { (ops.preview_file)(c_path.as_ptr()) };
    if ok {
        Ok(())
    } else {
        Err("could not open attachment preview".to_string())
    }
}

#[allow(unsafe_code)]
pub fn ios_share_file(path: &Path) -> Result<(), String> {
    let ops = *REGISTERED_IOS_ATTACHMENT_OPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(ops) = ops else {
        return Err("iOS attachment share bridge is not registered".to_string());
    };
    let c_path = std::ffi::CString::new(path.to_string_lossy().as_ref())
        .map_err(|_| "attachment path contains interior NUL".to_string())?;
    // SAFETY: `c_path` is a valid NUL-terminated UTF-8 C string for the duration of the call.
    let ok = unsafe { (ops.share_file)(c_path.as_ptr()) };
    if ok {
        Ok(())
    } else {
        Err("could not open attachment share sheet".to_string())
    }
}

/// Production attachment opener (`NSWorkspace` with `/usr/bin/open` fallback on macOS,
/// `QLPreviewController` on iOS).
pub struct SystemAttachmentOpener;

impl AttachmentOpener for SystemAttachmentOpener {
    fn open_file(&self, path: &Path) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            use objc2_app_kit::NSWorkspace;
            use objc2_foundation::{NSString, NSURL};

            let ns_path = NSString::from_str(&path.to_string_lossy());
            let file_url = NSURL::fileURLWithPath(&ns_path);
            let ws = NSWorkspace::sharedWorkspace();
            if ws.openURL(&file_url) {
                return Ok(());
            }

            let status = Command::new("/usr/bin/open")
                .arg(path)
                .status()
                .map_err(|e| format!("failed to launch /usr/bin/open: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("/usr/bin/open exited with status {status}"))
            }
        }
        #[cfg(target_os = "ios")]
        {
            ios_preview_file(path)
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            let status = Command::new("xdg-open")
                .arg(path)
                .status()
                .map_err(|e| format!("failed to launch xdg-open: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("xdg-open exited with status {status}"))
            }
        }
    }
}

/// Production native open dialog (`NSOpenPanel` on macOS) for attaching Composer files.
pub struct SystemOpenChooser;

impl AttachmentOpenChooser for SystemOpenChooser {
    fn choose_open_paths(&self, default_dir: Option<&Path>) -> Result<Vec<PathBuf>, String> {
        #[cfg(target_os = "macos")]
        {
            use objc2::MainThreadMarker;
            use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
            use objc2_foundation::{NSString, NSURL};

            let mtm = MainThreadMarker::new()
                .ok_or_else(|| "NSOpenPanel must run on the macOS main thread".to_string())?;
            let panel = NSOpenPanel::openPanel(mtm);
            panel.setCanChooseFiles(true);
            panel.setCanChooseDirectories(false);
            panel.setAllowsMultipleSelection(true);
            if let Some(dir) = default_dir
                && dir.is_dir()
            {
                let ns_dir = NSString::from_str(&dir.to_string_lossy());
                let dir_url = NSURL::fileURLWithPath(&ns_dir);
                panel.setDirectoryURL(Some(&dir_url));
            }
            let response = panel.runModal();
            if response != NSModalResponseOK {
                return Ok(Vec::new());
            }
            let urls = panel.URLs();
            let mut paths = Vec::with_capacity(urls.count());
            for url in urls.iter() {
                if let Some(p) = url.path() {
                    paths.push(PathBuf::from(p.to_string()));
                }
            }
            Ok(paths)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = default_dir;
            Err("native open dialog is only supported on macOS".to_string())
        }
    }
}

/// Production native save dialog (`NSSavePanel` on macOS).
pub struct SystemSaveChooser;

impl AttachmentSaveChooser for SystemSaveChooser {
    fn choose_save_path(
        &self,
        suggested_filename: &str,
        default_dir: Option<&Path>,
    ) -> Result<Option<PathBuf>, String> {
        #[cfg(target_os = "macos")]
        {
            use objc2::MainThreadMarker;
            use objc2_app_kit::{NSModalResponseOK, NSSavePanel};
            use objc2_foundation::{NSString, NSURL};

            let mtm = MainThreadMarker::new()
                .ok_or_else(|| "NSSavePanel must run on the macOS main thread".to_string())?;
            let panel = NSSavePanel::savePanel(mtm);
            panel.setCanCreateDirectories(true);
            let ns_name = NSString::from_str(suggested_filename);
            panel.setNameFieldStringValue(&ns_name);
            if let Some(dir) = default_dir
                && dir.is_dir()
            {
                let ns_dir = NSString::from_str(&dir.to_string_lossy());
                let dir_url = NSURL::fileURLWithPath(&ns_dir);
                panel.setDirectoryURL(Some(&dir_url));
            }
            let response = panel.runModal();
            if response == NSModalResponseOK {
                Ok(panel
                    .URL()
                    .and_then(|u| u.path())
                    .map(|p| PathBuf::from(p.to_string())))
            } else {
                Ok(None)
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (suggested_filename, default_dir);
            Err("native save dialog is only supported on macOS".to_string())
        }
    }
}

fn default_downloads_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let downloads = PathBuf::from(home).join("Downloads");
    downloads.is_dir().then_some(downloads)
}

/// Guesses a MIME content type from a file extension.
pub fn guess_content_type(path: &Path) -> &'static str {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return "application/octet-stream";
    };
    match ext.to_ascii_lowercase().as_str() {
        "txt" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// Formats an attachment byte count (`"512 B"`, `"12 KB"`, `"2.4 MB"`).
pub fn format_attachment_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Reads a local file from `path` into an [`AttachmentPayload`] ready for draft/Outbox storage.
pub fn load_attachment_payload(path: &Path) -> Result<AttachmentPayload, String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file.", path.display()));
    }
    if meta.len() as usize > MAX_ATTACHMENT_BYTES {
        return Err(format!(
            "Attachment {} is {}; the limit is 25 MB.",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
            format_attachment_size(meta.len())
        ));
    }
    let bytes =
        std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let raw_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment");
    let filename = safe_filename(raw_name);
    let content_type = guess_content_type(path).to_string();
    let size_bytes = bytes.len() as u64;
    Ok(AttachmentPayload {
        filename,
        content_type,
        content_base64: STANDARD.encode(&bytes),
        path: Some(path.to_string_lossy().to_string()),
        size_bytes: Some(size_bytes),
    })
}

/// On-demand remote RFC 5322 raw-message fetcher `(account_id, mailbox, uid)`.
pub type RawMessageFetcher =
    Arc<dyn Fn(&str, &str, u32) -> Result<Option<Vec<u8>>, SyncError> + Send + Sync>;

/// Attachment resolution, Open, and Save service with injectable platform seams.
#[derive(Clone)]
pub struct AttachmentService {
    opener: Arc<dyn AttachmentOpener>,
    open_chooser: Arc<dyn AttachmentOpenChooser>,
    save_chooser: Arc<dyn AttachmentSaveChooser>,
    uses_system_save_chooser: bool,
    remote_fetcher: Option<RawMessageFetcher>,
    temp_root: PathBuf,
    default_save_dir: Option<PathBuf>,
}

impl Default for AttachmentService {
    fn default() -> Self {
        let mut service = Self::new(
            Arc::new(SystemAttachmentOpener),
            Arc::new(SystemSaveChooser),
        );
        service.uses_system_save_chooser = true;
        service
    }
}

impl AttachmentService {
    /// Creates an [`AttachmentService`] with explicit opener and save-chooser backends.
    pub fn new(
        opener: Arc<dyn AttachmentOpener>,
        save_chooser: Arc<dyn AttachmentSaveChooser>,
    ) -> Self {
        Self {
            opener,
            open_chooser: Arc::new(SystemOpenChooser),
            save_chooser,
            uses_system_save_chooser: false,
            remote_fetcher: None,
            temp_root: std::env::temp_dir(),
            default_save_dir: default_downloads_dir(),
        }
    }

    /// Whether this service uses the default OS save chooser (as opposed to an injected test chooser).
    pub fn uses_system_save_chooser(&self) -> bool {
        self.uses_system_save_chooser
    }

    /// Configures a remote [`RawMessageFetcher`] fallback used when no local [`MailProvider`]
    /// matches the message's `Account`.
    pub fn with_remote_fetcher(mut self, fetcher: RawMessageFetcher) -> Self {
        self.remote_fetcher = Some(fetcher);
        self
    }

    /// Returns the configured remote [`RawMessageFetcher`], if any.
    pub fn remote_fetcher(&self) -> Option<&RawMessageFetcher> {
        self.remote_fetcher.as_ref()
    }

    /// Overrides the file-picker chooser used when attaching files in the Composer.
    pub fn with_open_chooser(mut self, chooser: Arc<dyn AttachmentOpenChooser>) -> Self {
        self.open_chooser = chooser;
        self
    }

    /// Prompts the user to pick one or more files to attach in the Composer.
    pub fn choose_attachments(&self) -> Result<Vec<PathBuf>, String> {
        self.open_chooser
            .choose_open_paths(self.default_save_dir.as_deref())
    }

    /// Overrides the temporary root directory used when opening attachments.
    pub fn with_temp_root(mut self, dir: PathBuf) -> Self {
        self.temp_root = dir;
        self
    }

    /// Overrides the default initial directory passed to the save chooser.
    pub fn with_default_save_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.default_save_dir = dir;
        self
    }

    /// Reads attachment `(message_id, index)` bytes from local SQLite `bodies.raw`, or
    /// fetches the missing RFC 5322 message body on demand via the matching [`MailProvider`]
    /// or configured [`RawMessageFetcher`].
    pub fn resolve_attachment(
        &self,
        store: &Store,
        providers: &mut [Box<dyn MailProvider>],
        message_id: i64,
        index: usize,
    ) -> Result<AttachmentContent, AttachmentError> {
        self.resolve_attachment_with_fetcher(store, providers, None, message_id, index)
    }

    /// Reads attachment `(message_id, index)` bytes from local SQLite `bodies.raw`, or
    /// fetches the missing RFC 5322 message body on demand via `providers` or `fetcher`
    /// (falling back to the service's configured [`Self::with_remote_fetcher`]).
    pub fn resolve_attachment_with_fetcher(
        &self,
        store: &Store,
        providers: &mut [Box<dyn MailProvider>],
        fetcher: Option<&RawMessageFetcher>,
        message_id: i64,
        index: usize,
    ) -> Result<AttachmentContent, AttachmentError> {
        if let Some(att) = store.message_attachment(message_id, index)? {
            return Ok(att);
        }

        // Only fetch remotely if raw body bytes are missing locally.
        if store.message_raw_bytes(message_id)?.is_some() {
            return Err(AttachmentError::NotFound);
        }

        let locator = store
            .message_locator(message_id)?
            .ok_or(AttachmentError::NotFound)?;

        let raw = if let Some(provider) = find_provider_for_account(providers, &locator.account_id)
        {
            let fetched = provider.fetch_bodies(&locator.mailbox, &[locator.uid])?;
            fetched
                .into_iter()
                .find(|m| m.uid == locator.uid)
                .map(|m| m.raw)
                .ok_or(AttachmentError::NotFound)?
        } else if let Some(remote_fetch) = fetcher.or(self.remote_fetcher.as_ref()) {
            remote_fetch(&locator.account_id, &locator.mailbox, locator.uid)?
                .ok_or(AttachmentError::NotFound)?
        } else {
            return Err(AttachmentError::NotFound);
        };

        store.store_message_body_raw(message_id, &raw)?;
        extract_attachment_content(&raw, index).ok_or(AttachmentError::NotFound)
    }

    fn write_staged_attachment(
        &self,
        content: &AttachmentContent,
    ) -> Result<PathBuf, AttachmentError> {
        let name = safe_filename(&content.filename);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = self
            .temp_root
            .join(format!("normie-attachment-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }

        let target = dir.join(&name);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&target)?;
        file.write_all(&content.content)?;
        file.flush()?;
        drop(file);
        quarantine_file(&target);
        Ok(target)
    }

    /// Stages `content` to a sanitized temporary file (`0600`) for system share/export sheets.
    pub fn stage_attachment_file(
        &self,
        content: &AttachmentContent,
    ) -> Result<PathBuf, AttachmentError> {
        self.write_staged_attachment(content)
    }

    /// Writes `content` to a sanitized temporary path (`0600`), marks quarantine, and opens it
    /// in the default application (refusing risky executables).
    pub fn open_attachment(&self, content: &AttachmentContent) -> Result<PathBuf, AttachmentError> {
        let name = safe_filename(&content.filename);
        if is_risky_filename(&name) {
            return Err(AttachmentError::RiskyFile(name));
        }
        let target = self.write_staged_attachment(content)?;
        self.opener
            .open_file(&target)
            .map_err(AttachmentError::Opener)?;
        Ok(target)
    }

    /// Prompts for a destination path, writes `content`, and marks macOS quarantine.
    pub fn save_attachment(
        &self,
        content: &AttachmentContent,
    ) -> Result<Option<PathBuf>, AttachmentError> {
        let name = safe_filename(&content.filename);
        let Some(dest) = self
            .save_chooser
            .choose_save_path(&name, self.default_save_dir.as_deref())
            .map_err(AttachmentError::Chooser)?
        else {
            return Ok(None);
        };

        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, &content.content)?;
        quarantine_file(&dest);
        Ok(Some(dest))
    }
}

fn find_provider_for_account<'a>(
    providers: &'a mut [Box<dyn MailProvider>],
    account_id: &str,
) -> Option<&'a mut Box<dyn MailProvider>> {
    if let Some(pos) = providers
        .iter()
        .position(|p| p.account_id() == Some(account_id))
    {
        return providers.get_mut(pos);
    }
    if providers.len() == 1 && providers[0].account_id().is_none() {
        return providers.get_mut(0);
    }
    None
}
