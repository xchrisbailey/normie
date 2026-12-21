# Release & Version Bump

Procedure for bumping Normie's workspace version and shipping a signed/notarized macOS release.

## Steps

1. **Bump workspace version on a branch:**
   - Create `chore/bump-X.Y.Z` from up-to-date `main`.
   - Update `[workspace.package] version = "X.Y.Z"` in `Cargo.toml`.
   - Run `cargo update --workspace` and verify `git diff Cargo.lock` updates only the workspace crates.
   - Commit `chore: bump version to X.Y.Z` and push (`git push -u origin chore/bump-X.Y.Z`).

2. **Open PR & wait for CI:**
   - Open a PR targeting `main` (`gh pr create --base main --head chore/bump-X.Y.Z ...`).
   - Watch checks with a 60-second poll interval to avoid flooding context:
     ```sh
     gh pr checks <pr-number> --watch --fail-fast -i 60
     ```

3. **Merge, clean up, and tag:**
   - Merge with a merge commit (not squash) and delete the branch:
     ```sh
     git checkout main && gh pr merge <pr-number> --merge --delete-branch
     git pull --ff-only origin main && git fetch --prune origin
     ```
   - Create a **lightweight** tag on the `main` merge commit and push it:
     ```sh
     git tag vX.Y.Z && git push origin vX.Y.Z
     ```
   - `.github/workflows/release.yml` verifies `vX.Y.Z` matches `Cargo.toml`, signs/notarizes `Normie.app` and the `.dmg`, and creates the GitHub Release `Normie X.Y.Z`.

## iOS TestFlight

`.github/workflows/ios-testflight.yml` archives `ios/Normie/Normie.xcodeproj`, exports a signed `.ipa` using `ios/ExportOptions.plist` (`manual` signing with stored certificates only — never minting ephemeral certificates), and uploads to TestFlight via `xcrun altool --upload-app`.

### Triggers

- Push a lightweight tag `ios-vX.Y.Z` (or `ios-vX.Y.Z+N`) matching `[workspace.package] version` in `Cargo.toml`.
- Or run `gh workflow run ios-testflight.yml` (`workflow_dispatch`, with optional `build_number` and `upload_to_testflight`).

### Required GitHub Actions Secrets & Variables

- `IOS_CSC_LINK` (secret): Base64-encoded Apple Distribution `.p12` certificate (`base64 -i ios-dist.p12 | pbcopy`).
- `IOS_CSC_KEY_PASSWORD` (secret): Password protecting `IOS_CSC_LINK`.
- `IOS_PROVISIONING_PROFILE` (secret): Base64-encoded App Store Connect `.mobileprovision` profile for `dev.normie.app`.
- `APPLE_API_KEY_P8` (secret): Contents of the App Store Connect API `.p8` key (`AuthKey_<ID>.p8`, shared with macOS release).
- `APPLE_API_KEY_ID` (secret): App Store Connect API Key ID.
- `APPLE_API_ISSUER` (secret): App Store Connect API Issuer UUID.
- `IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID` (variable, optional): Reversed iOS Google OAuth client ID URL scheme (e.g. `com.googleusercontent.apps.<id>`) injected into `CFBundleURLTypes`.

## iOS OTA (Tailscale)

Run `./scripts/ios-ota.sh` (pass `--skip-rust` if only Swift/plist files changed) to rebuild `NormieCore.xcframework` for `aarch64-apple-ios` (Release), resolve and validate `IOS_GOOGLE_OAUTH_REVERSED_CLIENT_ID` (failing before archive or publish if empty or still `normie-ios-placeholder`), archive and export `Normie.ipa`, verify the baked `Info.plist` OAuth scheme inside the `.ipa`, and publish to `~/ota` for Tailscale OTA installation.
