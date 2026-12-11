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
