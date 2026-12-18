//! User-data directory and SQLite path resolution matching Electron `v0.1.3`.

use std::path::{Path, PathBuf};
use thiserror::Error;

/// Inputs used to resolve Normie's user-data directory and SQLite database path.
#[derive(Debug, Clone, Default)]
pub struct PathInputs {
    pub home_dir: Option<PathBuf>,
    pub normie_user_data: Option<PathBuf>,
    pub normie_db: Option<PathBuf>,
    pub use_fake: bool,
}

impl PathInputs {
    /// Captures path inputs from the process environment.
    pub fn from_env(use_fake: bool) -> Self {
        let non_empty = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let home_dir = non_empty("HOME");
        let normie_user_data = non_empty("NORMIE_USER_DATA");
        let normie_db = non_empty("NORMIE_DB");
        let env_fake = std::env::var("NORMIE_PROVIDER")
            .map(|v| v == "fake")
            .unwrap_or(false);
        Self {
            home_dir,
            normie_user_data,
            normie_db,
            use_fake: use_fake || env_fake,
        }
    }
}

/// Errors returned when resolving Normie storage paths.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PathError {
    #[error("could not determine user home directory (`HOME` is unset)")]
    MissingHomeDir,
}

/// Resolves Normie's user-data directory (`~/Library/Application Support/normie` on macOS
/// and `<sandbox>/Library/Application Support/normie` on iOS, matching Electron
/// `app.getPath('userData')` on both case-insensitive and case-sensitive APFS).
pub fn resolve_user_data_dir(inputs: &PathInputs) -> Result<PathBuf, PathError> {
    resolve_user_data_dir_for(inputs, std::env::consts::OS)
}

/// Resolves Normie's user-data directory for an explicit `target_os` (`"macos"`, `"ios"`, etc.).
pub fn resolve_user_data_dir_for(
    inputs: &PathInputs,
    target_os: &str,
) -> Result<PathBuf, PathError> {
    if let Some(dir) = &inputs.normie_user_data {
        return Ok(dir.clone());
    }
    let home = inputs.home_dir.as_ref().ok_or(PathError::MissingHomeDir)?;
    if matches!(target_os, "macos" | "ios") {
        return Ok(home.join("Library/Application Support/normie"));
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("normie"));
    }
    Ok(home.join(".local/share/normie"))
}

/// Resolves the SQLite database path, honoring `NORMIE_DB` if set.
pub fn resolve_db_path(user_data_dir: &Path, inputs: &PathInputs) -> PathBuf {
    if let Some(db) = &inputs.normie_db {
        return db.clone();
    }
    let filename = if inputs.use_fake {
        "normie-fake.sqlite"
    } else {
        "normie.sqlite"
    };
    user_data_dir.join(filename)
}

/// Returns `true` for legacy Electron cache files (`snapshot.json`) that Rust Normie ignores.
pub fn is_ignored_legacy_file(path: impl AsRef<Path>) -> bool {
    path.as_ref()
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name == "snapshot.json")
}
