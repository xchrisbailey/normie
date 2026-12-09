//! Error types for macOS bundling, signing, notarization, and packaging.

use std::path::PathBuf;
use thiserror::Error;

/// Errors returned by `normie-bundle` operations.
#[derive(Debug, Error)]
pub enum BundleError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("SVG parse error: {0}")]
    SvgParse(String),

    #[error("image encoding error: {0}")]
    PngEncode(String),

    #[error("command `{cmd}` failed (status {status}): {stderr}")]
    CommandFailed {
        cmd: String,
        status: String,
        stderr: String,
    },

    #[error("signing policy rejected identity: {0}")]
    SigningPolicy(String),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
}
