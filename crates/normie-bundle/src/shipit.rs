//! `v0.2.0` `ShipIt` trampoline builder and public API.

use crate::error::BundleError;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub use crate::shipit_core::{LAUNCH_ARG, main_entry, resolve_launch_target, run_shipit_args};

const SHIPIT_STANDALONE_SOURCE: &str = concat!(
    include_str!("shipit_core.rs"),
    "\nfn main() -> std::process::ExitCode {\n    main_entry()\n}\n"
);

const SQUIRREL_STUB_SOURCE: &str =
    "#[unsafe(no_mangle)]\npub extern \"C\" fn normie_squirrel_trampoline_stub() {}\n";

fn compile_with_rustc(args: &[&str], source: &str, out_path: &Path) -> Result<(), BundleError> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| BundleError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let mut child = Command::new(&rustc)
        .args(args)
        .arg("-")
        .arg("-o")
        .arg(out_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| BundleError::Io {
            path: Path::new(&rustc).to_path_buf(),
            source,
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(source.as_bytes())
            .map_err(|source| BundleError::Io {
                path: out_path.to_path_buf(),
                source,
            })?;
    }

    let output = child.wait_with_output().map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;

    if !output.status.success() {
        return Err(BundleError::CommandFailed {
            cmd: format!("{rustc} {}", args.join(" ")),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// Compiles the minimal `ShipIt` Mach-O trampoline binary to `out_path`.
pub fn build_shipit_binary(out_path: &Path) -> Result<(), BundleError> {
    compile_with_rustc(
        &[
            "--edition",
            "2024",
            "-C",
            "opt-level=z",
            "-C",
            "strip=symbols",
        ],
        SHIPIT_STANDALONE_SOURCE,
        out_path,
    )
}

/// Compiles the minimal `Squirrel` stub Mach-O dylib to `out_path` so `Squirrel.framework`
/// passes strict Apple `codesign` bundle validation.
pub fn build_squirrel_stub_dylib(out_path: &Path) -> Result<(), BundleError> {
    compile_with_rustc(
        &[
            "--edition",
            "2024",
            "--crate-type",
            "cdylib",
            "-C",
            "opt-level=z",
            "-C",
            "strip=symbols",
        ],
        SQUIRREL_STUB_SOURCE,
        out_path,
    )
}
