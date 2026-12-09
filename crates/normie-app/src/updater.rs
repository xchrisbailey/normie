//! Self-updater engine for Normie (`v0.2.0+`).

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use thiserror::Error;

/// Default GitHub Releases manifest URL (`latest-mac.json`).
pub const DEFAULT_UPDATE_FEED_URL: &str =
    "https://github.com/xchrisbailey/normie/releases/latest/download/latest-mac.json";

/// Default macOS application bundle destination.
pub const DEFAULT_APP_BUNDLE_PATH: &str = "/Applications/Normie.app";

/// Canonical bundle identifier for Normie.
pub const NORMIE_BUNDLE_ID: &str = "dev.normie.app";

/// Canonical Apple Developer Team ID for Normie releases.
pub const NORMIE_TEAM_ID: &str = "5U2B7W5F39";

/// Environment variable overriding [`DEFAULT_UPDATE_FEED_URL`].
pub const UPDATE_FEED_ENV: &str = "NORMIE_UPDATE_FEED";

const FIRST_BACKGROUND_CHECK_DELAY: Duration = Duration::from_secs(30);
const BACKGROUND_CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
static INSTALL_SEQ: AtomicUsize = AtomicUsize::new(1);

/// Errors returned by the self-updater pipeline.
#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("invalid update manifest: {0}")]
    InvalidManifest(String),

    #[error("invalid version `{0}`: {1}")]
    InvalidVersion(String, String),

    #[error("HTTP request failed: {0}")]
    Http(String),

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("destination `{path}` is not writable: {reason}")]
    DestinationNotWritable { path: PathBuf, reason: String },

    #[error("SHA-256 verification failed: expected {expected}, got {actual}")]
    Sha256Mismatch { expected: String, actual: String },

    #[error("download size verification failed: expected {expected} bytes, got {actual} bytes")]
    SizeMismatch { expected: u64, actual: u64 },

    #[error("command `{cmd}` failed ({status}): {stderr}")]
    CommandFailed {
        cmd: String,
        status: String,
        stderr: String,
    },

    #[error("invalid application bundle: {0}")]
    InvalidBundle(String),

    #[error("code signature verification failed: {0}")]
    CodeSignatureInvalid(String),

    #[error("no update is ready to install")]
    NotReady,
}

/// Parsed `latest-mac.json` release manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub notes: String,
}

/// User-facing self-updater state machine, preserving Normie's `UpdateState` UI states.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    Available {
        version: String,
        notes: String,
        url: String,
    },
    Downloading {
        version: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    ReadyToRestart {
        version: String,
        notes: String,
        target_app: PathBuf,
    },
    Error {
        message: String,
    },
    ManualDownload {
        version: String,
        url: String,
        reason: String,
    },
}

/// Formats a user-facing note describing `state`, matching Normie's Electron `updateNote` copy.
pub fn update_note(state: &UpdateState, current_version: &str) -> String {
    match state {
        UpdateState::Idle => format!("Normie {current_version} is the latest version"),
        UpdateState::Checking => "Checking for updates…".to_string(),
        UpdateState::Available { version, .. } => format!("Normie {version} is available"),
        UpdateState::Downloading {
            version,
            downloaded_bytes,
            total_bytes,
        } => match total_bytes {
            Some(total) if *total > 0 => {
                let pct = ((*downloaded_bytes as f64 / *total as f64) * 100.0).clamp(0.0, 100.0);
                format!("Downloading Normie {version} ({pct:.0}%)…")
            }
            _ => format!("Downloading Normie {version}…"),
        },
        UpdateState::ReadyToRestart { version, .. } => {
            format!("Normie {version} is ready: Restart to Update installs it")
        }
        UpdateState::Error { message } => format!("Couldn’t update Normie: {message}"),
        UpdateState::ManualDownload {
            version, reason, ..
        } => {
            format!("Normie {version} is available ({reason}): Download update in browser")
        }
    }
}

/// Code signature verification policy applied to extracted `.app` bundles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeSignPolicy {
    /// Release policy: Apple Developer ID certificate for `bundle_id` and `team_id`.
    DeveloperId { bundle_id: String, team_id: String },
    /// Custom `SecRequirementCreateWithString` requirement expression.
    Requirement(String),
    /// Require a valid signature without checking a designated requirement expression.
    ValidSignatureOnly,
}

impl CodeSignPolicy {
    /// Strict production policy matching `dev.normie.app` and Team `5U2B7W5F39`.
    pub fn normie_release() -> Self {
        Self::DeveloperId {
            bundle_id: NORMIE_BUNDLE_ID.to_string(),
            team_id: NORMIE_TEAM_ID.to_string(),
        }
    }

    /// Formats the Apple Security requirement expression for this policy, if any.
    pub fn requirement_string(&self) -> Option<String> {
        match self {
            Self::DeveloperId { bundle_id, team_id } => Some(format!(
                "identifier \"{bundle_id}\" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and certificate leaf[subject.OU] = \"{team_id}\""
            )),
            Self::Requirement(expr) => Some(expr.clone()),
            Self::ValidSignatureOnly => None,
        }
    }
}

/// Configuration for [`Updater`].
#[derive(Debug, Clone)]
pub struct UpdaterConfig {
    pub feed_url: String,
    pub current_version: String,
    pub target_app: PathBuf,
    pub expected_bundle_id: String,
    pub code_sign_policy: CodeSignPolicy,
    pub background_enabled: bool,
}

impl UpdaterConfig {
    /// Builds default updater configuration, honoring `NORMIE_UPDATE_FEED`.
    pub fn from_env() -> Self {
        let env_feed = std::env::var(UPDATE_FEED_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self::with_feed_override(env_feed)
    }

    /// Builds updater configuration using an explicit optional feed override.
    pub fn with_feed_override(feed_override: Option<String>) -> Self {
        let feed_url = feed_override
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_UPDATE_FEED_URL.to_string());
        let target_app =
            infer_current_app_bundle().unwrap_or_else(|| PathBuf::from(DEFAULT_APP_BUNDLE_PATH));
        Self {
            feed_url,
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            target_app,
            expected_bundle_id: NORMIE_BUNDLE_ID.to_string(),
            code_sign_policy: CodeSignPolicy::normie_release(),
            background_enabled: true,
        }
    }
}

/// Infers the enclosing `.app` bundle path when running from inside a macOS bundle.
pub fn infer_current_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    for ancestor in exe.ancestors() {
        if ancestor.extension().and_then(|s| s.to_str()) == Some("app") {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

/// Parses a SemVer string, accepting an optional leading `v`/`V`.
pub fn parse_semver(raw: &str) -> Result<Version, UpdateError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    Version::parse(stripped)
        .map_err(|e| UpdateError::InvalidVersion(raw.to_string(), e.to_string()))
}

/// Returns `true` when `candidate` is strictly newer than `running` by SemVer 2.0 comparison.
pub fn is_newer_version(candidate: &str, running: &str) -> Result<bool, UpdateError> {
    Ok(parse_semver(candidate)? > parse_semver(running)?)
}

/// Parses and validates a `latest-mac.json` JSON manifest string.
pub fn parse_update_manifest(json_str: &str) -> Result<UpdateManifest, UpdateError> {
    let mut manifest: UpdateManifest =
        serde_json::from_str(json_str).map_err(|e| UpdateError::InvalidManifest(e.to_string()))?;

    let version = parse_semver(&manifest.version)?;
    manifest.version = version.to_string();

    let url = manifest.url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.len() <= "http://".len()
    {
        return Err(UpdateError::InvalidManifest(format!(
            "unsupported update URL `{}`",
            manifest.url
        )));
    }
    manifest.url = url.to_string();

    let sha = manifest.sha256.trim().to_ascii_lowercase();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::InvalidManifest(
            "sha256 must be a 64-character hex digest".to_string(),
        ));
    }
    manifest.sha256 = sha;

    Ok(manifest)
}

/// Computes the lowercase hex SHA-256 digest of the file at `path`.
pub fn sha256_file_hex(path: &Path) -> Result<String, UpdateError> {
    let mut file = File::open(path).map_err(|source| UpdateError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|source| UpdateError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Verifies `path` against `expected_hex` (case-insensitive) and optional `expected_size`.
pub fn verify_file_sha256(
    path: &Path,
    expected_hex: &str,
    expected_size: Option<u64>,
) -> Result<(), UpdateError> {
    if let Some(expected_len) = expected_size.filter(|&s| s > 0) {
        let actual_len = std::fs::metadata(path)
            .map_err(|source| UpdateError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .len();
        if actual_len != expected_len {
            return Err(UpdateError::SizeMismatch {
                expected: expected_len,
                actual: actual_len,
            });
        }
    }

    let expected = expected_hex.trim().to_ascii_lowercase();
    let actual = sha256_file_hex(path)?;
    if actual != expected {
        return Err(UpdateError::Sha256Mismatch { expected, actual });
    }
    Ok(())
}

/// Extracts `zip_path` into `dest_dir` via `/usr/bin/ditto -xk`.
pub fn extract_zip_with_ditto(zip_path: &Path, dest_dir: &Path) -> Result<(), UpdateError> {
    std::fs::create_dir_all(dest_dir).map_err(|source| UpdateError::Io {
        path: dest_dir.to_path_buf(),
        source,
    })?;
    let output = Command::new("/usr/bin/ditto")
        .arg("-xk")
        .arg(zip_path)
        .arg(dest_dir)
        .output()
        .map_err(|source| UpdateError::Io {
            path: PathBuf::from("/usr/bin/ditto"),
            source,
        })?;
    if !output.status.success() {
        return Err(UpdateError::CommandFailed {
            cmd: format!("ditto -xk {} {}", zip_path.display(), dest_dir.display()),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// Locates `Normie.app` (or the single `.app` bundle) inside an extracted directory.
pub fn find_app_bundle(dir: &Path) -> Result<PathBuf, UpdateError> {
    let preferred = dir.join("Normie.app");
    if preferred.is_dir() {
        return Ok(preferred);
    }

    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|source| UpdateError::Io {
        path: dir.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| UpdateError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() && path.extension().and_then(|s| s.to_str()) == Some("app") {
            candidates.push(path);
        }
    }

    match candidates.len() {
        1 => Ok(candidates.remove(0)),
        0 => Err(UpdateError::InvalidBundle(format!(
            "no .app bundle found in {}",
            dir.display()
        ))),
        n => Err(UpdateError::InvalidBundle(format!(
            "expected 1 .app bundle in {}, found {n}",
            dir.display()
        ))),
    }
}

/// Reads `(CFBundleIdentifier, CFBundleShortVersionString)` from `<app_path>/Contents/Info.plist`.
pub fn read_bundle_info(app_path: &Path) -> Result<(String, String), UpdateError> {
    let plist_path = app_path.join("Contents/Info.plist");
    if !plist_path.is_file() {
        return Err(UpdateError::InvalidBundle(format!(
            "missing Info.plist at {}",
            plist_path.display()
        )));
    }
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&plist_path)
        .output()
        .map_err(|source| UpdateError::Io {
            path: PathBuf::from("/usr/bin/plutil"),
            source,
        })?;
    if !output.status.success() {
        return Err(UpdateError::CommandFailed {
            cmd: format!("plutil -convert json -o - {}", plist_path.display()),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|e| {
        UpdateError::InvalidBundle(format!(
            "failed to parse Info.plist JSON at {}: {e}",
            plist_path.display()
        ))
    })?;
    let bundle_id = val
        .get("CFBundleIdentifier")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            UpdateError::InvalidBundle("Info.plist missing CFBundleIdentifier".to_string())
        })?;
    let version = val
        .get("CFBundleShortVersionString")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            UpdateError::InvalidBundle("Info.plist missing CFBundleShortVersionString".to_string())
        })?;
    Ok((bundle_id.to_string(), version.to_string()))
}

/// Verifies `app_path`'s code signature via macOS `SecStaticCodeCheckValidityWithErrors`.
#[cfg(target_os = "macos")]
pub fn verify_app_signature(app_path: &Path, policy: &CodeSignPolicy) -> Result<(), UpdateError> {
    use core_foundation::base::{CFRelease, CFTypeRef, OSStatus, TCFType};
    use core_foundation::error::{CFError, CFErrorRef};
    use core_foundation::string::{CFString, CFStringRef};
    use core_foundation::url::{CFURL, CFURLRef};

    #[repr(C)]
    struct OpaqueSecStaticCode {
        _private: [u8; 0],
    }
    #[repr(C)]
    struct OpaqueSecRequirement {
        _private: [u8; 0],
    }

    type SecStaticCodeRef = *const OpaqueSecStaticCode;
    type SecRequirementRef = *const OpaqueSecRequirement;
    type SecCSFlags = u32;

    const K_SEC_CS_DEFAULT_FLAGS: SecCSFlags = 0;
    const K_SEC_CS_CHECK_ALL_ARCHITECTURES: SecCSFlags = 1 << 0;
    const K_SEC_CS_CHECK_NESTED_CODE: SecCSFlags = 1 << 3;
    const K_SEC_CS_STRICT_VALIDATE: SecCSFlags = 1 << 4;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecStaticCodeCreateWithPath(
            path: CFURLRef,
            flags: SecCSFlags,
            static_code: *mut SecStaticCodeRef,
        ) -> OSStatus;
        fn SecRequirementCreateWithString(
            text: CFStringRef,
            flags: SecCSFlags,
            requirement: *mut SecRequirementRef,
        ) -> OSStatus;
        fn SecStaticCodeCheckValidityWithErrors(
            static_code: SecStaticCodeRef,
            flags: SecCSFlags,
            requirement: SecRequirementRef,
            error: *mut CFErrorRef,
        ) -> OSStatus;
    }

    struct ScopedCfRef(CFTypeRef);
    impl Drop for ScopedCfRef {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CFRelease(self.0);
                }
            }
        }
    }

    let url = CFURL::from_path(app_path, true).ok_or_else(|| {
        UpdateError::CodeSignatureInvalid(format!(
            "could not create CFURL for {}",
            app_path.display()
        ))
    })?;

    let mut static_code: SecStaticCodeRef = std::ptr::null();
    let create_status = unsafe {
        SecStaticCodeCreateWithPath(
            url.as_concrete_TypeRef(),
            K_SEC_CS_DEFAULT_FLAGS,
            &mut static_code,
        )
    };
    if create_status != 0 || static_code.is_null() {
        return Err(UpdateError::CodeSignatureInvalid(format!(
            "SecStaticCodeCreateWithPath failed with OSStatus {create_status}"
        )));
    }
    let _code_guard = ScopedCfRef(static_code.cast());

    let mut req_ref: SecRequirementRef = std::ptr::null();
    let _req_guard = if let Some(req_expr) = policy.requirement_string() {
        let cf_req = CFString::new(&req_expr);
        let req_status = unsafe {
            SecRequirementCreateWithString(
                cf_req.as_concrete_TypeRef(),
                K_SEC_CS_DEFAULT_FLAGS,
                &mut req_ref,
            )
        };
        if req_status != 0 || req_ref.is_null() {
            return Err(UpdateError::CodeSignatureInvalid(format!(
                "SecRequirementCreateWithString failed for `{req_expr}` with OSStatus {req_status}"
            )));
        }
        Some(ScopedCfRef(req_ref.cast()))
    } else {
        None
    };

    let flags =
        K_SEC_CS_CHECK_NESTED_CODE | K_SEC_CS_STRICT_VALIDATE | K_SEC_CS_CHECK_ALL_ARCHITECTURES;
    let mut cf_err: CFErrorRef = std::ptr::null_mut();
    let check_status =
        unsafe { SecStaticCodeCheckValidityWithErrors(static_code, flags, req_ref, &mut cf_err) };
    let err_detail = if !cf_err.is_null() {
        let err = unsafe { CFError::wrap_under_create_rule(cf_err) };
        Some(err.description().to_string())
    } else {
        None
    };

    if check_status != 0 {
        return Err(UpdateError::CodeSignatureInvalid(match err_detail {
            Some(detail) => format!("OSStatus {check_status}: {detail}"),
            None => {
                format!("SecStaticCodeCheckValidityWithErrors returned OSStatus {check_status}")
            }
        }));
    }

    Ok(())
}

/// Recursively strips `com.apple.quarantine` extended attributes without following symlinks.
pub fn strip_quarantine_xattr(root: &Path) -> Result<(), UpdateError> {
    const QUARANTINE_ATTR: &[u8] = b"com.apple.quarantine\0";

    fn remove_one(path: &Path) -> Result<(), UpdateError> {
        let c_path = to_cstring(path)?;
        let rc = unsafe {
            libc::removexattr(
                c_path.as_ptr(),
                QUARANTINE_ATTR.as_ptr().cast(),
                libc::XATTR_NOFOLLOW,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ENOATTR | libc::ENOENT | libc::ENOTSUP) => Ok(()),
            _ => Err(UpdateError::Io {
                path: path.to_path_buf(),
                source: err,
            }),
        }
    }

    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        remove_one(&path)?;
        let meta = std::fs::symlink_metadata(&path).map_err(|source| UpdateError::Io {
            path: path.clone(),
            source,
        })?;
        if meta.file_type().is_dir() {
            for entry in std::fs::read_dir(&path).map_err(|source| UpdateError::Io {
                path: path.clone(),
                source,
            })? {
                let entry = entry.map_err(|source| UpdateError::Io {
                    path: path.clone(),
                    source,
                })?;
                stack.push(entry.path());
            }
        }
    }

    Ok(())
}

fn to_cstring(path: &Path) -> Result<CString, UpdateError> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| UpdateError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path"),
    })
}

fn is_permission_or_readonly(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(
            err.raw_os_error(),
            Some(libc::EACCES | libc::EPERM | libc::EROFS)
        )
}

/// Checks whether the destination bundle and its parent directory are writable by the current user.
pub fn is_destination_writable(target_app: &Path) -> bool {
    let Some(parent) = target_app.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    let Ok(parent_c) = to_cstring(parent) else {
        return false;
    };
    if unsafe { libc::access(parent_c.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
        return false;
    }
    if target_app.exists() {
        let Ok(target_c) = to_cstring(target_app) else {
            return false;
        };
        if unsafe { libc::access(target_c.as_ptr(), libc::W_OK) } != 0 {
            return false;
        }
    }
    true
}

struct FlockGuard {
    file: File,
}

impl FlockGuard {
    fn lock_exclusive(path: &Path) -> Result<Self, UpdateError> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|source| {
                if is_permission_or_readonly(&source) {
                    UpdateError::DestinationNotWritable {
                        path: path.parent().unwrap_or(path).to_path_buf(),
                        reason: source.to_string(),
                    }
                } else {
                    UpdateError::Io {
                        path: path.to_path_buf(),
                        source,
                    }
                }
            })?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(UpdateError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::last_os_error(),
            });
        }
        Ok(Self { file })
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Atomically installs `staged_app` over `target_app` using POSIX `flock` and `renamex_np(RENAME_SWAP)`.
pub fn install_app_bundle(staged_app: &Path, target_app: &Path) -> Result<(), UpdateError> {
    let parent = target_app.parent().ok_or_else(|| {
        UpdateError::InvalidBundle(format!("target has no parent: {}", target_app.display()))
    })?;
    if !parent.is_dir() {
        return Err(UpdateError::DestinationNotWritable {
            path: parent.to_path_buf(),
            reason: "destination directory does not exist".to_string(),
        });
    }

    let lock_name = format!(
        ".{}.install.lock",
        target_app
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Normie.app")
    );
    let _lock = FlockGuard::lock_exclusive(&parent.join(lock_name))?;

    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let sibling_stage = parent.join(format!(
        ".{}.install-{}-{seq}",
        target_app
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Normie.app"),
        std::process::id()
    ));
    if sibling_stage.exists() {
        let _ = std::fs::remove_dir_all(&sibling_stage);
    }

    // Stage on the exact same filesystem volume as `target_app` so `renamex_np` is atomic.
    match std::fs::rename(staged_app, &sibling_stage) {
        Ok(()) => {}
        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
            let output = Command::new("/usr/bin/ditto")
                .arg(staged_app)
                .arg(&sibling_stage)
                .output()
                .map_err(|source| UpdateError::Io {
                    path: PathBuf::from("/usr/bin/ditto"),
                    source,
                })?;
            if !output.status.success() {
                let _ = std::fs::remove_dir_all(&sibling_stage);
                return Err(UpdateError::CommandFailed {
                    cmd: format!("ditto {} {}", staged_app.display(), sibling_stage.display()),
                    status: output.status.to_string(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
        }
        Err(err) if is_permission_or_readonly(&err) => {
            return Err(UpdateError::DestinationNotWritable {
                path: parent.to_path_buf(),
                reason: err.to_string(),
            });
        }
        Err(err) => {
            return Err(UpdateError::Io {
                path: sibling_stage,
                source: err,
            });
        }
    }

    if target_app.exists() {
        let from_c = to_cstring(&sibling_stage)?;
        let to_c = to_cstring(target_app)?;
        let rc = unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_SWAP) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            let _ = std::fs::remove_dir_all(&sibling_stage);
            if is_permission_or_readonly(&err) {
                return Err(UpdateError::DestinationNotWritable {
                    path: parent.to_path_buf(),
                    reason: err.to_string(),
                });
            }
            return Err(UpdateError::Io {
                path: target_app.to_path_buf(),
                source: err,
            });
        }
        let _ = std::fs::remove_dir_all(&sibling_stage);
    } else if let Err(err) = std::fs::rename(&sibling_stage, target_app) {
        let _ = std::fs::remove_dir_all(&sibling_stage);
        if is_permission_or_readonly(&err) {
            return Err(UpdateError::DestinationNotWritable {
                path: parent.to_path_buf(),
                reason: err.to_string(),
            });
        }
        return Err(UpdateError::Io {
            path: target_app.to_path_buf(),
            source: err,
        });
    }

    Ok(())
}

/// Builds the detached `/usr/bin/open -n <app_path>` command and argument vector.
pub fn relaunch_command_args(target_app: &Path) -> (String, Vec<String>) {
    (
        "/bin/sh".to_string(),
        vec![
            "-c".to_string(),
            "sleep 0.25 && exec /usr/bin/open -n \"$1\"".to_string(),
            "_".to_string(),
            target_app.to_string_lossy().into_owned(),
        ],
    )
}

/// Spawns a detached `/usr/bin/open -n <target_app>` helper so the swapped bundle relaunches after exit.
pub fn relaunch_app(target_app: &Path) -> Result<(), UpdateError> {
    let (cmd, args) = relaunch_command_args(target_app);
    let mut command = Command::new(&cmd);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    command.spawn().map_err(|source| UpdateError::Io {
        path: PathBuf::from(cmd),
        source,
    })?;
    Ok(())
}

fn http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build();
    config.new_agent()
}

/// Fetches and parses `latest-mac.json` from `feed_url`. Returns `Ok(None)` on `204 No Content`.
pub fn fetch_update_manifest(
    feed_url: &str,
    current_version: &str,
) -> Result<Option<UpdateManifest>, UpdateError> {
    let agent = http_agent();
    let mut response = agent
        .get(feed_url)
        .header("User-Agent", &format!("normie/{current_version}"))
        .call()
        .map_err(|e| UpdateError::Http(e.to_string()))?;

    let status = response.status().as_u16();
    if status == 204 {
        return Ok(None);
    }
    if status != 200 {
        return Err(UpdateError::Http(format!(
            "update feed {feed_url} returned HTTP {status}"
        )));
    }

    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| UpdateError::Http(format!("failed reading manifest body: {e}")))?;
    parse_update_manifest(&body).map(Some)
}

fn download_file_with_progress(
    url: &str,
    dest_path: &Path,
    expected_total: Option<u64>,
    current_version: &str,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<(), UpdateError> {
    let agent = http_agent();
    let response = agent
        .get(url)
        .header("User-Agent", &format!("normie/{current_version}"))
        .call()
        .map_err(|e| UpdateError::Http(e.to_string()))?;

    let status = response.status().as_u16();
    if status != 200 {
        return Err(UpdateError::Http(format!(
            "download {url} returned HTTP {status}"
        )));
    }

    let content_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0);
    let total = expected_total.filter(|&n| n > 0).or(content_len);

    let mut reader = response.into_body().into_reader();
    let mut out = File::create(dest_path).map_err(|source| UpdateError::Io {
        path: dest_path.to_path_buf(),
        source,
    })?;

    let mut buf = [0u8; 32 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_reported: u64 = 0;
    on_progress(0, total);
    loop {
        let n = reader.read(&mut buf).map_err(|source| UpdateError::Io {
            path: dest_path.to_path_buf(),
            source,
        })?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|source| UpdateError::Io {
            path: dest_path.to_path_buf(),
            source,
        })?;
        downloaded += n as u64;
        if downloaded.saturating_sub(last_reported) >= 64 * 1024 {
            last_reported = downloaded;
            on_progress(downloaded, total);
        }
    }
    out.flush().map_err(|source| UpdateError::Io {
        path: dest_path.to_path_buf(),
        source,
    })?;
    on_progress(downloaded, total);
    Ok(())
}

/// Thread-safe handle driving self-update checks, verification, atomic swap, and relaunch.
#[derive(Clone)]
pub struct Updater {
    config: Arc<UpdaterConfig>,
    state: Arc<Mutex<UpdateState>>,
    in_flight: Arc<AtomicBool>,
}

impl std::fmt::Debug for Updater {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Updater")
            .field("config", &self.config)
            .field("state", &self.state())
            .finish()
    }
}

impl Updater {
    /// Creates a new [`Updater`] initialized in [`UpdateState::Idle`].
    pub fn new(config: UpdaterConfig) -> Self {
        Self {
            config: Arc::new(config),
            state: Arc::new(Mutex::new(UpdateState::Idle)),
            in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Returns the updater configuration.
    pub fn config(&self) -> &UpdaterConfig {
        &self.config
    }

    /// Returns the current [`UpdateState`].
    pub fn state(&self) -> UpdateState {
        self.state.lock().unwrap().clone()
    }

    fn emit(&self, next: UpdateState, on_state: &mut impl FnMut(UpdateState)) {
        *self.state.lock().unwrap() = next.clone();
        on_state(next);
    }

    /// Runs a complete synchronous update check/download/verify/swap cycle, invoking `on_state` on every transition.
    pub fn check_now_blocking(&self, mut on_state: impl FnMut(UpdateState)) -> UpdateState {
        if let UpdateState::ReadyToRestart { .. } = self.state() {
            return self.state();
        }

        self.emit(UpdateState::Checking, &mut on_state);

        let manifest =
            match fetch_update_manifest(&self.config.feed_url, &self.config.current_version) {
                Ok(Some(m)) => m,
                Ok(None) => {
                    self.emit(UpdateState::Idle, &mut on_state);
                    return UpdateState::Idle;
                }
                Err(err) => {
                    let s = UpdateState::Error {
                        message: err.to_string(),
                    };
                    self.emit(s.clone(), &mut on_state);
                    return s;
                }
            };

        match is_newer_version(&manifest.version, &self.config.current_version) {
            Ok(true) => {}
            Ok(false) => {
                self.emit(UpdateState::Idle, &mut on_state);
                return UpdateState::Idle;
            }
            Err(err) => {
                let s = UpdateState::Error {
                    message: err.to_string(),
                };
                self.emit(s.clone(), &mut on_state);
                return s;
            }
        }

        self.emit(
            UpdateState::Available {
                version: manifest.version.clone(),
                notes: manifest.notes.clone(),
                url: manifest.url.clone(),
            },
            &mut on_state,
        );

        if !is_destination_writable(&self.config.target_app) {
            let reason = format!(
                "{} is not writable",
                self.config
                    .target_app
                    .parent()
                    .unwrap_or(&self.config.target_app)
                    .display()
            );
            let s = UpdateState::ManualDownload {
                version: manifest.version,
                url: manifest.url,
                reason,
            };
            self.emit(s.clone(), &mut on_state);
            return s;
        }

        match self.download_verify_and_install(&manifest, &mut on_state) {
            Ok(()) => {
                let s = UpdateState::ReadyToRestart {
                    version: manifest.version,
                    notes: manifest.notes,
                    target_app: self.config.target_app.clone(),
                };
                self.emit(s.clone(), &mut on_state);
                s
            }
            Err(UpdateError::DestinationNotWritable { reason, .. }) => {
                let s = UpdateState::ManualDownload {
                    version: manifest.version,
                    url: manifest.url,
                    reason,
                };
                self.emit(s.clone(), &mut on_state);
                s
            }
            Err(err) => {
                let s = UpdateState::Error {
                    message: err.to_string(),
                };
                self.emit(s.clone(), &mut on_state);
                s
            }
        }
    }

    fn download_verify_and_install(
        &self,
        manifest: &UpdateManifest,
        on_state: &mut impl FnMut(UpdateState),
    ) -> Result<(), UpdateError> {
        let work_dir = TempDir::new().map_err(|source| UpdateError::Io {
            path: std::env::temp_dir(),
            source,
        })?;
        let zip_path = work_dir.path().join("update.zip");
        let extract_dir = work_dir.path().join("extracted");

        let version = manifest.version.clone();
        download_file_with_progress(
            &manifest.url,
            &zip_path,
            Some(manifest.size),
            &self.config.current_version,
            |downloaded_bytes, total_bytes| {
                self.emit(
                    UpdateState::Downloading {
                        version: version.clone(),
                        downloaded_bytes,
                        total_bytes,
                    },
                    on_state,
                );
            },
        )?;

        verify_file_sha256(&zip_path, &manifest.sha256, Some(manifest.size))?;
        extract_zip_with_ditto(&zip_path, &extract_dir)?;

        let app_bundle = find_app_bundle(&extract_dir)?;
        let (bundle_id, bundle_version) = read_bundle_info(&app_bundle)?;
        if bundle_id != self.config.expected_bundle_id {
            return Err(UpdateError::InvalidBundle(format!(
                "expected bundle identifier `{}`, found `{bundle_id}`",
                self.config.expected_bundle_id
            )));
        }
        if !is_newer_version(&bundle_version, &self.config.current_version)? {
            return Err(UpdateError::InvalidBundle(format!(
                "extracted bundle version `{bundle_version}` is not newer than `{}`",
                self.config.current_version
            )));
        }

        verify_app_signature(&app_bundle, &self.config.code_sign_policy)?;
        strip_quarantine_xattr(&app_bundle)?;
        install_app_bundle(&app_bundle, &self.config.target_app)?;
        Ok(())
    }

    /// Spawns a background thread to run [`Self::check_now_blocking`] unless already in flight or ready.
    pub fn spawn_check(&self, on_state: impl Fn(UpdateState) + Send + Sync + 'static) {
        if matches!(self.state(), UpdateState::ReadyToRestart { .. }) {
            on_state(self.state());
            return;
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let this = self.clone();
        std::thread::Builder::new()
            .name("normie-updater".to_string())
            .spawn(move || {
                struct ResetFlag(Arc<AtomicBool>);
                impl Drop for ResetFlag {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _guard = ResetFlag(Arc::clone(&this.in_flight));
                this.check_now_blocking(on_state);
            })
            .ok();
    }

    /// Starts the periodic background update loop (30s after launch, then every 4 hours).
    pub fn start_background_loop(&self, on_state: impl Fn(UpdateState) + Send + Sync + 'static) {
        if !self.config.background_enabled {
            return;
        }
        let this = self.clone();
        let cb = Arc::new(on_state);
        std::thread::Builder::new()
            .name("normie-updater-bg".to_string())
            .spawn(move || {
                std::thread::sleep(FIRST_BACKGROUND_CHECK_DELAY);
                loop {
                    if !matches!(this.state(), UpdateState::ReadyToRestart { .. })
                        && this
                            .in_flight
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                    {
                        let cb_ref = Arc::clone(&cb);
                        this.check_now_blocking(|s| cb_ref(s));
                        this.in_flight.store(false, Ordering::Release);
                    }
                    std::thread::sleep(BACKGROUND_CHECK_INTERVAL);
                }
            })
            .ok();
    }

    /// Relaunches the swapped `.app` via detached `/usr/bin/open -n` when in [`UpdateState::ReadyToRestart`].
    pub fn install_and_relaunch(&self) -> Result<(), UpdateError> {
        match self.state() {
            UpdateState::ReadyToRestart { target_app, .. } => relaunch_app(&target_app),
            _ => Err(UpdateError::NotReady),
        }
    }
}
