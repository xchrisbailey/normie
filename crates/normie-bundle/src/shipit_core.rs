//! `v0.2.0` `ShipIt` transition trampoline logic (shared between library tests and standalone binary).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Magic first argument passed by `Squirrel.Mac` when relaunching the swapped `.app`.
pub const LAUNCH_ARG: &str = "___launch___";

/// Resolves the `.app` bundle path to launch when `ShipIt` is invoked with `___launch___`.
pub fn resolve_launch_target(
    args: &[String],
    current_exe: Option<&Path>,
) -> Result<PathBuf, String> {
    let command = args.get(1).map(String::as_str).unwrap_or("");
    if command != LAUNCH_ARG {
        return Err(format!(
            "expected `{LAUNCH_ARG}` as first argument, got `{command}`"
        ));
    }

    if let Some(target) = args.get(2).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(target));
    }

    if let Some(exe) = current_exe {
        for ancestor in exe.ancestors() {
            if ancestor.extension().and_then(|s| s.to_str()) == Some("app") {
                return Ok(ancestor.to_path_buf());
            }
        }
    }

    Err("missing target .app bundle path and could not infer enclosing .app".to_string())
}

/// Entrypoint for the `ShipIt` trampoline binary.
pub fn run_shipit_args(args: &[String], current_exe: Option<&Path>) -> ExitCode {
    let target = match resolve_launch_target(args, current_exe) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("ShipIt: {err}");
            return ExitCode::FAILURE;
        }
    };

    if !target.exists() {
        eprintln!("ShipIt: target bundle does not exist: {}", target.display());
        return ExitCode::FAILURE;
    }

    match Command::new("/usr/bin/open").arg(&target).status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!(
                "ShipIt: /usr/bin/open {} failed ({status})",
                target.display()
            );
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("ShipIt: failed to run /usr/bin/open: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Binary entrypoint used by both `src/bin/shipit.rs` and standalone `rustc` builds.
pub fn main_entry() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let exe = std::env::current_exe().ok();
    run_shipit_args(&args, exe.as_deref())
}
