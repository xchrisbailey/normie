//! CLI entrypoint for repo-owned macOS bundling, icon rendering, signing, and notarization.

use normie_bundle::bundle::{
    BundleConfig, NotaryConfig, assemble_app_bundle, package_release, should_include_shipit,
    verify_gatekeeper,
};
use normie_bundle::error::BundleError;
use normie_bundle::icon::render_icns_from_icon;
use normie_bundle::sign::{NORMIE_TEAM_ID, SigningPolicy};
use std::path::PathBuf;
use std::process::ExitCode;

fn print_usage() {
    eprintln!(
        "\
Usage:
  normie-bundle app [OPTIONS]       Assemble and sign Normie.app
  normie-bundle package [OPTIONS]   Assemble, sign, optionally notarize, and build .zip + .dmg
  normie-bundle icon --icon <PATH> --out <PATH>

Options:
  --version <SEMVER>        Bundle version (default: workspace version)
  --binary <PATH>           Path to compiled Normie Mach-O executable
  --icon <PATH>             Path to PNG or SVG icon (default: build/icon.png; alias: --svg)
  --entitlements <PATH>     Path to entitlements plist (default: build/entitlements.mac.plist)
  --out-dir <DIR>           Output directory (default: dist)
  --include-shipit          Force bundling v0.2.0 ShipIt trampoline
  --no-shipit               Force omitting ShipIt trampoline
  --shipit-bin <PATH>       Use prebuilt ShipIt binary instead of compiling via rustc
  --identity <NAME>         Override code-signing identity (or NORMIE_SIGN_IDENTITY)
  --require-developer-id    Fail unless a Developer ID Application certificate is used
  --team-id <TEAM_ID>       Expected Apple Team ID (default: 5U2B7W5F39 when --require-developer-id)
  --notarize                Submit .app and .dmg to Apple notarytool and staple both
  --apple-api-key <PATH>    App Store Connect API .p8 path (or APPLE_API_KEY)
  --apple-api-key-id <ID>   App Store Connect API key ID (or APPLE_API_KEY_ID)
  --apple-api-issuer <UUID> App Store Connect API issuer ID (or APPLE_API_ISSUER)
  --verify-gatekeeper       Run spctl + stapler validate checks after packaging
  --release-repo <OWNER/REPO>
                            GitHub repo slug for latest-mac.json URL (default: xchrisbailey/normie)
  --download-base-url <URL> Override download base URL in latest-mac.json
  --notes <TEXT>            Optional release notes string in latest-mac.json
"
    );
}

#[derive(Default)]
struct CliOpts {
    version: Option<String>,
    binary: Option<PathBuf>,
    icon: Option<PathBuf>,
    entitlements: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    include_shipit: Option<bool>,
    shipit_bin: Option<PathBuf>,
    identity: Option<String>,
    require_developer_id: bool,
    team_id: Option<String>,
    notarize: bool,
    apple_api_key: Option<PathBuf>,
    apple_api_key_id: Option<String>,
    apple_api_issuer: Option<String>,
    verify_gatekeeper: bool,
    release_repo: Option<String>,
    download_base_url: Option<String>,
    notes: Option<String>,
    icon_out: Option<PathBuf>,
}

fn next_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, BundleError> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| BundleError::InvalidConfig(format!("missing value for {flag}")))
}

fn parse_opts(args: &[String]) -> Result<CliOpts, BundleError> {
    let mut opts = CliOpts::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--version" => opts.version = Some(next_val(args, &mut i, "--version")?),
            "--binary" => opts.binary = Some(PathBuf::from(next_val(args, &mut i, "--binary")?)),
            "--icon" | "--svg" => {
                opts.icon = Some(PathBuf::from(next_val(args, &mut i, "--icon")?))
            }
            "--entitlements" => {
                opts.entitlements = Some(PathBuf::from(next_val(args, &mut i, "--entitlements")?));
            }
            "--out-dir" => {
                opts.out_dir = Some(PathBuf::from(next_val(args, &mut i, "--out-dir")?));
            }
            "--include-shipit" => opts.include_shipit = Some(true),
            "--no-shipit" => opts.include_shipit = Some(false),
            "--shipit-bin" => {
                opts.shipit_bin = Some(PathBuf::from(next_val(args, &mut i, "--shipit-bin")?));
            }
            "--identity" => opts.identity = Some(next_val(args, &mut i, "--identity")?),
            "--require-developer-id" => opts.require_developer_id = true,
            "--team-id" => opts.team_id = Some(next_val(args, &mut i, "--team-id")?),
            "--notarize" => opts.notarize = true,
            "--apple-api-key" => {
                opts.apple_api_key =
                    Some(PathBuf::from(next_val(args, &mut i, "--apple-api-key")?));
            }
            "--apple-api-key-id" => {
                opts.apple_api_key_id = Some(next_val(args, &mut i, "--apple-api-key-id")?);
            }
            "--apple-api-issuer" => {
                opts.apple_api_issuer = Some(next_val(args, &mut i, "--apple-api-issuer")?);
            }
            "--verify-gatekeeper" => opts.verify_gatekeeper = true,
            "--release-repo" => {
                opts.release_repo = Some(next_val(args, &mut i, "--release-repo")?);
            }
            "--download-base-url" => {
                opts.download_base_url = Some(next_val(args, &mut i, "--download-base-url")?);
            }
            "--notes" => opts.notes = Some(next_val(args, &mut i, "--notes")?),
            "--out" => opts.icon_out = Some(PathBuf::from(next_val(args, &mut i, "--out")?)),
            other => {
                return Err(BundleError::InvalidConfig(format!(
                    "unknown argument `{other}`"
                )));
            }
        }
        i += 1;
    }
    Ok(opts)
}

fn build_bundle_config(opts: &CliOpts) -> Result<BundleConfig, BundleError> {
    let version = opts
        .version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    let app_binary = opts.binary.clone().ok_or_else(|| {
        BundleError::InvalidConfig(
            "--binary <PATH> is required (e.g. target/release/normie-app)".into(),
        )
    })?;
    let icon = opts
        .icon
        .clone()
        .unwrap_or_else(|| PathBuf::from("build/icon.png"));
    let entitlements_path = opts
        .entitlements
        .clone()
        .unwrap_or_else(|| PathBuf::from("build/entitlements.mac.plist"));
    let entitlements = entitlements_path.is_file().then_some(entitlements_path);
    let out_dir = opts
        .out_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("dist"));

    let env_shipit = std::env::var("NORMIE_INCLUDE_SHIPIT").ok();
    let include_shipit =
        should_include_shipit(&version, opts.include_shipit, env_shipit.as_deref())?;

    let explicit_identity = opts
        .identity
        .clone()
        .or_else(|| std::env::var("NORMIE_SIGN_IDENTITY").ok());
    let required_team_id = opts.team_id.clone().or_else(|| {
        opts.require_developer_id
            .then(|| NORMIE_TEAM_ID.to_string())
    });

    Ok(BundleConfig {
        version,
        app_binary,
        icon,
        entitlements,
        out_dir,
        include_shipit,
        shipit_bin: opts.shipit_bin.clone(),
        signing_policy: SigningPolicy {
            explicit_identity,
            require_developer_id: opts.require_developer_id,
            required_team_id,
        },
        release_repo: opts.release_repo.clone(),
        download_base_url: opts.download_base_url.clone(),
        notes: opts.notes.clone(),
    })
}

fn build_notary_config(opts: &CliOpts) -> Result<Option<NotaryConfig>, BundleError> {
    if !opts.notarize {
        return Ok(None);
    }
    let key_path = opts
        .apple_api_key
        .clone()
        .or_else(|| std::env::var("APPLE_API_KEY").ok().map(PathBuf::from))
        .ok_or_else(|| {
            BundleError::InvalidConfig(
                "--notarize requires --apple-api-key or APPLE_API_KEY".to_string(),
            )
        })?;
    let key_id = opts
        .apple_api_key_id
        .clone()
        .or_else(|| std::env::var("APPLE_API_KEY_ID").ok())
        .ok_or_else(|| {
            BundleError::InvalidConfig(
                "--notarize requires --apple-api-key-id or APPLE_API_KEY_ID".to_string(),
            )
        })?;
    let issuer = opts
        .apple_api_issuer
        .clone()
        .or_else(|| std::env::var("APPLE_API_ISSUER").ok())
        .ok_or_else(|| {
            BundleError::InvalidConfig(
                "--notarize requires --apple-api-issuer or APPLE_API_ISSUER".to_string(),
            )
        })?;
    Ok(Some(NotaryConfig {
        key_path,
        key_id,
        issuer,
    }))
}

fn run() -> Result<(), BundleError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(subcommand) = args.first().map(String::as_str) else {
        print_usage();
        return Err(BundleError::InvalidConfig("missing subcommand".to_string()));
    };

    if matches!(subcommand, "-h" | "--help" | "help") {
        print_usage();
        return Ok(());
    }

    let opts = parse_opts(&args[1..])?;
    match subcommand {
        "icon" => {
            let icon = opts.icon.unwrap_or_else(|| PathBuf::from("build/icon.png"));
            let out = opts.icon_out.ok_or_else(|| {
                BundleError::InvalidConfig("--out <PATH> is required".to_string())
            })?;
            render_icns_from_icon(&icon, &out)?;
            println!("rendered {}", out.display());
        }
        "app" => {
            let config = build_bundle_config(&opts)?;
            let assembled = assemble_app_bundle(&config)?;
            println!(
                "assembled {} (identity={}, shipit={})",
                assembled.app_path.display(),
                assembled.identity.as_codesign_arg(),
                assembled.include_shipit
            );
        }
        "package" => {
            let config = build_bundle_config(&opts)?;
            let notary = build_notary_config(&opts)?;
            let packaged = package_release(&config, notary.as_ref())?;
            if opts.verify_gatekeeper && notary.is_none() {
                verify_gatekeeper(&packaged.bundle.app_path, Some(&packaged.dmg_path))?;
            }
            println!("app: {}", packaged.bundle.app_path.display());
            println!("zip: {}", packaged.zip_path.display());
            println!("dmg: {}", packaged.dmg_path.display());
            println!("manifest: {}", packaged.manifest_path.display());
        }
        other => {
            print_usage();
            return Err(BundleError::InvalidConfig(format!(
                "unknown subcommand `{other}`"
            )));
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("normie-bundle: {err}");
            ExitCode::FAILURE
        }
    }
}
