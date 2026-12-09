//! macOS code signing identity selection and inside-out `codesign` execution.

use crate::error::BundleError;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Apple Developer Team ID for Normie releases.
pub const NORMIE_TEAM_ID: &str = "5U2B7W5F39";

/// Self-signed local certificate name used when Developer ID is absent.
pub const LOCAL_SIGNING_IDENTITY: &str = "Normie Local Signing";

const DEVELOPER_ID_PREFIX: &str = "Developer ID Application: ";

/// Resolved macOS code-signing identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigningIdentity {
    DeveloperId(String),
    LocalSelfSigned(String),
    AdHoc,
}

impl SigningIdentity {
    pub fn as_codesign_arg(&self) -> &str {
        match self {
            Self::DeveloperId(name) | Self::LocalSelfSigned(name) => name,
            Self::AdHoc => "-",
        }
    }

    pub fn is_developer_id(&self) -> bool {
        matches!(self, Self::DeveloperId(_))
    }
}

/// Options controlling signing identity selection.
#[derive(Debug, Clone, Default)]
pub struct SigningPolicy {
    pub explicit_identity: Option<String>,
    pub require_developer_id: bool,
    pub required_team_id: Option<String>,
}

/// Parses `security find-identity -v -p codesigning` output into identity names.
pub fn parse_security_identities(stdout: &str) -> Vec<String> {
    let mut identities = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(first_quote) = trimmed.find('"') else {
            continue;
        };
        let Some(last_quote) = trimmed.rfind('"') else {
            continue;
        };
        if last_quote > first_quote {
            let prefix = &trimmed[..first_quote];
            if prefix.contains(')') {
                identities.push(trimmed[first_quote + 1..last_quote].to_string());
            }
        }
    }
    identities
}

/// Queries macOS Keychain for available code-signing identities.
pub fn query_keychain_identities() -> Vec<String> {
    let Ok(output) = Command::new("/usr/bin/security")
        .args(["find-identity", "-v", "-p", "codesigning"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_security_identities(&String::from_utf8_lossy(&output.stdout))
}

/// Selects the best signing identity from available keychain identities under `policy`.
pub fn select_signing_identity(
    available: &[String],
    policy: &SigningPolicy,
) -> Result<SigningIdentity, BundleError> {
    if let Some(explicit) = policy
        .explicit_identity
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        if explicit == "-" {
            if policy.require_developer_id {
                return Err(BundleError::SigningPolicy(
                    "ad-hoc signing ('-') is disallowed when Developer ID is required".to_string(),
                ));
            }
            return Ok(SigningIdentity::AdHoc);
        }
        if explicit.starts_with(DEVELOPER_ID_PREFIX) {
            if let Some(team) = &policy.required_team_id
                && !explicit.contains(&format!("({team})"))
            {
                return Err(BundleError::SigningPolicy(format!(
                    "identity `{explicit}` does not match required Team ID `{team}`"
                )));
            }
            return Ok(SigningIdentity::DeveloperId(explicit.to_string()));
        }
        if policy.require_developer_id {
            return Err(BundleError::SigningPolicy(format!(
                "identity `{explicit}` is not a Developer ID Application certificate"
            )));
        }
        return Ok(SigningIdentity::LocalSelfSigned(explicit.to_string()));
    }

    if let Some(team) = &policy.required_team_id {
        let team_suffix = format!("({team})");
        if let Some(found) = available
            .iter()
            .find(|id| id.starts_with(DEVELOPER_ID_PREFIX) && id.contains(&team_suffix))
        {
            return Ok(SigningIdentity::DeveloperId(found.clone()));
        }
        if policy.require_developer_id {
            return Err(BundleError::SigningPolicy(format!(
                "no Developer ID Application certificate found for Team ID `{team}`"
            )));
        }
    }

    if let Some(found) = available
        .iter()
        .find(|id| id.starts_with(DEVELOPER_ID_PREFIX))
    {
        return Ok(SigningIdentity::DeveloperId(found.clone()));
    }

    if policy.require_developer_id {
        return Err(BundleError::SigningPolicy(
            "no Developer ID Application certificate found in keychain".to_string(),
        ));
    }

    if let Some(local) = available.iter().find(|id| *id == LOCAL_SIGNING_IDENTITY) {
        return Ok(SigningIdentity::LocalSelfSigned(local.clone()));
    }

    Ok(SigningIdentity::AdHoc)
}

/// Builds the `codesign` CLI arguments for signing a Mach-O binary or bundle.
pub fn build_codesign_args(
    identity: &SigningIdentity,
    entitlements: Option<&Path>,
    target: &Path,
) -> Vec<String> {
    let mut args = vec!["--force".to_string()];
    if identity.is_developer_id() {
        args.push("--options".to_string());
        args.push("runtime".to_string());
        args.push("--timestamp".to_string());
    }
    if let Some(plist) = entitlements {
        args.push("--entitlements".to_string());
        args.push(plist.to_string_lossy().into_owned());
    }
    args.push("--sign".to_string());
    args.push(identity.as_codesign_arg().to_string());
    args.push(target.to_string_lossy().into_owned());
    args
}

/// Runs `/usr/bin/codesign` with the provided argument list.
fn run_codesign(args: &[String]) -> Result<(), BundleError> {
    let output = Command::new("/usr/bin/codesign")
        .args(args)
        .output()
        .map_err(|source| BundleError::Io {
            path: PathBuf::from("/usr/bin/codesign"),
            source,
        })?;
    if !output.status.success() {
        return Err(BundleError::CommandFailed {
            cmd: format!("codesign {}", args.join(" ")),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// Signs `app_path` inside-out and verifies with `codesign --verify --deep --strict`.
pub fn sign_app_inside_out(
    app_path: &Path,
    identity: &SigningIdentity,
    entitlements: Option<&Path>,
) -> Result<(), BundleError> {
    let contents = app_path.join("Contents");
    let frameworks_dir = contents.join("Frameworks");

    if frameworks_dir.is_dir() {
        let squirrel_fw = frameworks_dir.join("Squirrel.framework");
        if squirrel_fw.is_dir() {
            let shipit = squirrel_fw.join("Versions/A/Resources/ShipIt");
            if shipit.is_file() {
                run_codesign(&build_codesign_args(identity, entitlements, &shipit))?;
            }
            run_codesign(&build_codesign_args(identity, None, &squirrel_fw))?;
        }

        for entry in std::fs::read_dir(&frameworks_dir).map_err(|source| BundleError::Io {
            path: frameworks_dir.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| BundleError::Io {
                path: frameworks_dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path == squirrel_fw {
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) == Some("dylib") || path.is_dir() {
                run_codesign(&build_codesign_args(identity, None, &path))?;
            }
        }
    }

    let macos_dir = contents.join("MacOS");
    if macos_dir.is_dir() {
        for entry in std::fs::read_dir(&macos_dir).map_err(|source| BundleError::Io {
            path: macos_dir.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| BundleError::Io {
                path: macos_dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path.is_file() {
                run_codesign(&build_codesign_args(identity, entitlements, &path))?;
            }
        }
    }

    run_codesign(&build_codesign_args(identity, entitlements, app_path))?;
    verify_codesign_strict(app_path)
}

/// Signs a `.dmg` disk image (Developer ID uses `--timestamp`; ad-hoc is skipped or signed cleanly).
pub fn sign_dmg(dmg_path: &Path, identity: &SigningIdentity) -> Result<(), BundleError> {
    let mut args = vec!["--force".to_string()];
    if identity.is_developer_id() {
        args.push("--timestamp".to_string());
    }
    args.push("--sign".to_string());
    args.push(identity.as_codesign_arg().to_string());
    args.push(dmg_path.to_string_lossy().into_owned());
    run_codesign(&args)
}

/// Verifies an `.app` bundle with `codesign --verify --deep --strict --verbose=2`.
pub fn verify_codesign_strict(app_path: &Path) -> Result<(), BundleError> {
    let output = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "--verbose=2"])
        .arg(app_path)
        .output()
        .map_err(|source| BundleError::Io {
            path: PathBuf::from("/usr/bin/codesign"),
            source,
        })?;
    if !output.status.success() {
        return Err(BundleError::CommandFailed {
            cmd: format!("codesign --verify --deep --strict {}", app_path.display()),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(())
}
