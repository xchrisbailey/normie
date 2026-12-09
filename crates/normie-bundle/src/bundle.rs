//! macOS `.app` bundle assembly, `.zip` / `.dmg` creation, notarization, and stapling.

use crate::error::BundleError;
use crate::icon::render_icns_from_svg;
use crate::plist::{
    BundleMetadata, PKG_INFO_BYTES, render_info_plist, render_squirrel_framework_info_plist,
};
use crate::shipit::{build_shipit_binary, build_squirrel_stub_dylib};
use crate::sign::{
    SigningIdentity, SigningPolicy, query_keychain_identities, select_signing_identity,
    sign_app_inside_out, sign_dmg, verify_codesign_strict,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Default GitHub repository slug used to build `latest-mac.json` download URLs.
pub const DEFAULT_RELEASE_REPO: &str = "xchrisbailey/normie";

/// Apple notarization credentials (App Store Connect API key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotaryConfig {
    pub key_path: PathBuf,
    pub key_id: String,
    pub issuer: String,
}

/// Configuration for assembling `Normie.app` and optional release archives.
#[derive(Debug, Clone)]
pub struct BundleConfig {
    pub version: String,
    pub app_binary: PathBuf,
    pub svg_icon: PathBuf,
    pub entitlements: Option<PathBuf>,
    pub out_dir: PathBuf,
    pub include_shipit: bool,
    pub shipit_bin: Option<PathBuf>,
    pub signing_policy: SigningPolicy,
    pub release_repo: Option<String>,
    pub download_base_url: Option<String>,
    pub notes: Option<String>,
}

/// Output produced by [`assemble_app_bundle`].
#[derive(Debug, Clone)]
pub struct AssembledBundle {
    pub app_path: PathBuf,
    pub identity: SigningIdentity,
    pub include_shipit: bool,
}

/// Output produced by [`package_release`].
#[derive(Debug, Clone)]
pub struct PackagedRelease {
    pub bundle: AssembledBundle,
    pub zip_path: PathBuf,
    pub dmg_path: PathBuf,
    pub manifest_path: PathBuf,
}

#[derive(Serialize)]
struct LatestMacManifest {
    version: String,
    url: String,
    sha256: String,
    size: u64,
    notes: String,
}

fn parse_bool_env(val: &str) -> Result<bool, BundleError> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(BundleError::InvalidConfig(format!(
            "invalid boolean value `{other}` for NORMIE_INCLUDE_SHIPIT"
        ))),
    }
}

/// Resolves whether the `v0.2.0` `ShipIt` trampoline should be bundled.
///
/// Precedence: explicit CLI flag -> `NORMIE_INCLUDE_SHIPIT` env value -> `version == "0.2.0"`.
pub fn should_include_shipit(
    version: &str,
    explicit_flag: Option<bool>,
    env_override: Option<&str>,
) -> Result<bool, BundleError> {
    if let Some(flag) = explicit_flag {
        return Ok(flag);
    }
    if let Some(raw) = env_override.filter(|s| !s.trim().is_empty()) {
        return parse_bool_env(raw);
    }
    Ok(version == "0.2.0")
}

/// Returns the canonical release zip path (`Normie-<version>-arm64-mac.zip`).
pub fn release_zip_path(out_dir: &Path, version: &str) -> PathBuf {
    out_dir.join(format!("Normie-{version}-arm64-mac.zip"))
}

/// Returns the canonical release dmg path (`Normie-<version>-arm64.dmg`).
pub fn release_dmg_path(out_dir: &Path, version: &str) -> PathBuf {
    out_dir.join(format!("Normie-{version}-arm64.dmg"))
}

/// Computes SHA-256 (lowercase hex) and size of `zip_path` and writes `latest-mac.json` in `out_dir`.
pub fn write_latest_mac_manifest(
    out_dir: &Path,
    version: &str,
    zip_path: &Path,
    release_repo: Option<&str>,
    download_base_url: Option<&str>,
    notes: Option<&str>,
) -> Result<PathBuf, BundleError> {
    std::fs::create_dir_all(out_dir).map_err(|source| BundleError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;

    let mut file = std::fs::File::open(zip_path).map_err(|source| BundleError::Io {
        path: zip_path.to_path_buf(),
        source,
    })?;
    let size = file
        .metadata()
        .map_err(|source| BundleError::Io {
            path: zip_path.to_path_buf(),
            source,
        })?
        .len();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|source| BundleError::Io {
            path: zip_path.to_path_buf(),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let sha256 = hex::encode(hasher.finalize());

    let clean_version = version
        .trim()
        .strip_prefix('v')
        .or_else(|| version.trim().strip_prefix('V'))
        .unwrap_or_else(|| version.trim())
        .to_string();
    let zip_filename = zip_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            BundleError::InvalidConfig(format!("invalid zip filename at {}", zip_path.display()))
        })?;

    let url = if let Some(base) = download_base_url.map(str::trim).filter(|s| !s.is_empty()) {
        format!("{}/{}", base.trim_end_matches('/'), zip_filename)
    } else {
        let repo = release_repo
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_RELEASE_REPO);
        format!("https://github.com/{repo}/releases/download/v{clean_version}/{zip_filename}")
    };

    let manifest = LatestMacManifest {
        version: clean_version,
        url,
        sha256,
        size,
        notes: notes.unwrap_or("").to_string(),
    };
    let manifest_path = out_dir.join("latest-mac.json");
    let mut json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| BundleError::InvalidConfig(format!("failed to serialize manifest: {e}")))?;
    json.push('\n');
    std::fs::write(&manifest_path, json).map_err(|source| BundleError::Io {
        path: manifest_path.clone(),
        source,
    })?;
    Ok(manifest_path)
}

fn set_executable(path: &Path) -> Result<(), BundleError> {
    let mut perms = std::fs::metadata(path)
        .map_err(|source| BundleError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).map_err(|source| BundleError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn run_checked(cmd: &str, args: &[&str]) -> Result<(), BundleError> {
    let output = Command::new(cmd)
        .args(args)
        .output()
        .map_err(|source| BundleError::Io {
            path: PathBuf::from(cmd),
            source,
        })?;
    if !output.status.success() {
        return Err(BundleError::CommandFailed {
            cmd: format!("{cmd} {}", args.join(" ")),
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(())
}

fn write_squirrel_trampoline(
    contents_dir: &Path,
    minimum_system_version: &str,
    prebuilt_shipit: Option<&Path>,
) -> Result<(), BundleError> {
    let fw_dir = contents_dir.join("Frameworks/Squirrel.framework");
    let ver_a = fw_dir.join("Versions/A");
    let ver_a_resources = ver_a.join("Resources");
    std::fs::create_dir_all(&ver_a_resources).map_err(|source| BundleError::Io {
        path: ver_a_resources.clone(),
        source,
    })?;

    let fw_plist = ver_a_resources.join("Info.plist");
    std::fs::write(
        &fw_plist,
        render_squirrel_framework_info_plist(minimum_system_version),
    )
    .map_err(|source| BundleError::Io {
        path: fw_plist,
        source,
    })?;

    let shipit_dest = ver_a_resources.join("ShipIt");
    if let Some(prebuilt) = prebuilt_shipit {
        std::fs::copy(prebuilt, &shipit_dest).map_err(|source| BundleError::Io {
            path: shipit_dest.clone(),
            source,
        })?;
    } else {
        build_shipit_binary(&shipit_dest)?;
    }
    set_executable(&shipit_dest)?;

    let squirrel_dylib = ver_a.join("Squirrel");
    build_squirrel_stub_dylib(&squirrel_dylib)?;
    set_executable(&squirrel_dylib)?;

    let current_link = fw_dir.join("Versions/Current");
    symlink("A", &current_link).map_err(|source| BundleError::Io {
        path: current_link,
        source,
    })?;
    let res_link = fw_dir.join("Resources");
    symlink("Versions/Current/Resources", &res_link).map_err(|source| BundleError::Io {
        path: res_link,
        source,
    })?;
    let bin_link = fw_dir.join("Squirrel");
    symlink("Versions/Current/Squirrel", &bin_link).map_err(|source| BundleError::Io {
        path: bin_link,
        source,
    })?;

    Ok(())
}

/// Assembles and signs `Normie.app` inside `config.out_dir`.
pub fn assemble_app_bundle(config: &BundleConfig) -> Result<AssembledBundle, BundleError> {
    if !config.app_binary.is_file() {
        return Err(BundleError::InvalidConfig(format!(
            "app binary not found at {}",
            config.app_binary.display()
        )));
    }
    if !config.svg_icon.is_file() {
        return Err(BundleError::InvalidConfig(format!(
            "SVG icon not found at {}",
            config.svg_icon.display()
        )));
    }

    let available = query_keychain_identities();
    let identity = select_signing_identity(&available, &config.signing_policy)?;

    std::fs::create_dir_all(&config.out_dir).map_err(|source| BundleError::Io {
        path: config.out_dir.clone(),
        source,
    })?;

    let app_path = config.out_dir.join("Normie.app");
    if app_path.exists() {
        std::fs::remove_dir_all(&app_path).map_err(|source| BundleError::Io {
            path: app_path.clone(),
            source,
        })?;
    }

    let contents = app_path.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    std::fs::create_dir_all(&macos).map_err(|source| BundleError::Io {
        path: macos.clone(),
        source,
    })?;
    std::fs::create_dir_all(&resources).map_err(|source| BundleError::Io {
        path: resources.clone(),
        source,
    })?;

    let meta = BundleMetadata::normie(&config.version);

    let exe_dest = macos.join(&meta.executable);
    std::fs::copy(&config.app_binary, &exe_dest).map_err(|source| BundleError::Io {
        path: exe_dest.clone(),
        source,
    })?;
    set_executable(&exe_dest)?;

    let icns_dest = resources.join(&meta.icon_file);
    render_icns_from_svg(&config.svg_icon, &icns_dest)?;

    let info_plist_path = contents.join("Info.plist");
    std::fs::write(&info_plist_path, render_info_plist(&meta)).map_err(|source| {
        BundleError::Io {
            path: info_plist_path,
            source,
        }
    })?;

    let pkg_info_path = contents.join("PkgInfo");
    std::fs::write(&pkg_info_path, PKG_INFO_BYTES).map_err(|source| BundleError::Io {
        path: pkg_info_path,
        source,
    })?;

    if config.include_shipit {
        write_squirrel_trampoline(
            &contents,
            &meta.minimum_system_version,
            config.shipit_bin.as_deref(),
        )?;
    }

    sign_app_inside_out(&app_path, &identity, config.entitlements.as_deref())?;

    Ok(AssembledBundle {
        app_path,
        identity,
        include_shipit: config.include_shipit,
    })
}

/// Builds arguments for `xcrun notarytool submit ... --wait`.
pub fn notarytool_submit_args(artifact: &Path, notary: &NotaryConfig) -> Vec<String> {
    vec![
        "notarytool".to_string(),
        "submit".to_string(),
        artifact.to_string_lossy().into_owned(),
        "--key".to_string(),
        notary.key_path.to_string_lossy().into_owned(),
        "--key-id".to_string(),
        notary.key_id.clone(),
        "--issuer".to_string(),
        notary.issuer.clone(),
        "--wait".to_string(),
    ]
}

fn notarize_artifact(artifact: &Path, notary: &NotaryConfig) -> Result<(), BundleError> {
    let args = notarytool_submit_args(artifact, notary);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_checked("/usr/bin/xcrun", &arg_refs)
}

fn staple_and_validate(target: &Path) -> Result<(), BundleError> {
    let target_str = target.to_string_lossy();
    run_checked(
        "/usr/bin/xcrun",
        &["stapler", "staple", target_str.as_ref()],
    )?;
    run_checked(
        "/usr/bin/xcrun",
        &["stapler", "validate", target_str.as_ref()],
    )
}

/// Notarizes `app_path` via a temporary zip, then staples and validates `Normie.app`.
pub fn notarize_and_staple_app(app_path: &Path, notary: &NotaryConfig) -> Result<(), BundleError> {
    let parent = app_path.parent().unwrap_or_else(|| Path::new("."));
    let staging_zip = parent.join(format!(".normie-notary-{}.zip", std::process::id()));
    if staging_zip.exists() {
        let _ = std::fs::remove_file(&staging_zip);
    }
    create_release_zip(app_path, &staging_zip)?;
    let submit_res = notarize_artifact(&staging_zip, notary);
    let _ = std::fs::remove_file(&staging_zip);
    submit_res?;
    staple_and_validate(app_path)
}

/// Archives `app_path` into `zip_path` using `ditto -ck --keepParent`.
pub fn create_release_zip(app_path: &Path, zip_path: &Path) -> Result<(), BundleError> {
    if let Some(parent) = zip_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| BundleError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if zip_path.exists() {
        std::fs::remove_file(zip_path).map_err(|source| BundleError::Io {
            path: zip_path.to_path_buf(),
            source,
        })?;
    }
    let app_str = app_path.to_string_lossy();
    let zip_str = zip_path.to_string_lossy();
    run_checked(
        "/usr/bin/ditto",
        &["-ck", "--keepParent", app_str.as_ref(), zip_str.as_ref()],
    )
}

/// Creates a compressed UDZO `.dmg` containing `Normie.app` and an `/Applications` symlink,
/// then signs (when non-ad-hoc) and optionally notarizes & staples it.
pub fn create_release_dmg(
    app_path: &Path,
    dmg_path: &Path,
    identity: &SigningIdentity,
    notary: Option<&NotaryConfig>,
) -> Result<(), BundleError> {
    let parent = dmg_path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|source| BundleError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    if dmg_path.exists() {
        std::fs::remove_file(dmg_path).map_err(|source| BundleError::Io {
            path: dmg_path.to_path_buf(),
            source,
        })?;
    }

    let stage_dir = parent.join(format!(".normie-dmg-stage-{}", std::process::id()));
    if stage_dir.exists() {
        let _ = std::fs::remove_dir_all(&stage_dir);
    }
    std::fs::create_dir_all(&stage_dir).map_err(|source| BundleError::Io {
        path: stage_dir.clone(),
        source,
    })?;

    let result = (|| -> Result<(), BundleError> {
        let staged_app = stage_dir.join("Normie.app");
        let app_str = app_path.to_string_lossy();
        let staged_app_str = staged_app.to_string_lossy();
        run_checked(
            "/usr/bin/ditto",
            &[app_str.as_ref(), staged_app_str.as_ref()],
        )?;

        let apps_link = stage_dir.join("Applications");
        symlink("/Applications", &apps_link).map_err(|source| BundleError::Io {
            path: apps_link,
            source,
        })?;

        let stage_str = stage_dir.to_string_lossy();
        let dmg_str = dmg_path.to_string_lossy();
        run_checked(
            "/usr/bin/hdiutil",
            &[
                "create",
                "-volname",
                "Normie",
                "-srcfolder",
                stage_str.as_ref(),
                "-ov",
                "-format",
                "UDZO",
                dmg_str.as_ref(),
            ],
        )?;

        if !matches!(identity, SigningIdentity::AdHoc) {
            sign_dmg(dmg_path, identity)?;
        }

        if let Some(notary) = notary {
            notarize_artifact(dmg_path, notary)?;
            staple_and_validate(dmg_path)?;
        }

        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&stage_dir);
    result
}

/// Runs Gatekeeper verification (`codesign --verify`, `spctl --assess`, `stapler validate`).
pub fn verify_gatekeeper(app_path: &Path, dmg_path: Option<&Path>) -> Result<(), BundleError> {
    verify_codesign_strict(app_path)?;
    let app_str = app_path.to_string_lossy();
    run_checked("/usr/bin/xcrun", &["stapler", "validate", app_str.as_ref()])?;
    run_checked(
        "/usr/sbin/spctl",
        &[
            "--assess",
            "--type",
            "execute",
            "--verbose=2",
            app_str.as_ref(),
        ],
    )?;

    if let Some(dmg) = dmg_path {
        let dmg_str = dmg.to_string_lossy();
        run_checked(
            "/usr/sbin/spctl",
            &[
                "--assess",
                "--type",
                "open",
                "--context",
                "context:primary-signature",
                "--verbose=2",
                dmg_str.as_ref(),
            ],
        )?;
        run_checked("/usr/bin/xcrun", &["stapler", "validate", dmg_str.as_ref()])?;
    }

    Ok(())
}

/// Builds `Normie.app`, optionally notarizes/staples it, and creates `.zip` and `.dmg`.
pub fn package_release(
    config: &BundleConfig,
    notary: Option<&NotaryConfig>,
) -> Result<PackagedRelease, BundleError> {
    let bundle = assemble_app_bundle(config)?;

    if let Some(notary) = notary {
        notarize_and_staple_app(&bundle.app_path, notary)?;
    }

    let zip_path = release_zip_path(&config.out_dir, &config.version);
    create_release_zip(&bundle.app_path, &zip_path)?;

    let dmg_path = release_dmg_path(&config.out_dir, &config.version);
    create_release_dmg(&bundle.app_path, &dmg_path, &bundle.identity, notary)?;

    if notary.is_some() {
        verify_gatekeeper(&bundle.app_path, Some(&dmg_path))?;
    }

    let manifest_path = write_latest_mac_manifest(
        &config.out_dir,
        &config.version,
        &zip_path,
        config.release_repo.as_deref(),
        config.download_base_url.as_deref(),
        config.notes.as_deref(),
    )?;

    Ok(PackagedRelease {
        bundle,
        zip_path,
        dmg_path,
        manifest_path,
    })
}
