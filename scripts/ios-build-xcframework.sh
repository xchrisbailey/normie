#!/usr/bin/env bash
# Build NormieCore.xcframework and stage Rune's ios/RuneView Swift package under
# ios/Normie/Vendor/ using the Rune revision pinned in Cargo.toml / Cargo.lock.
#
# Usage:
#   scripts/ios-build-xcframework.sh [--target sim|device|all|sim-x86_64] [--debug|--release] [--universal-sim] [--out <dir>]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MANIFEST_PATH="$REPO_ROOT/Cargo.toml"
OUT_DIR="$REPO_ROOT/ios/Normie/Vendor"
TARGET_MODE="sim"
PROFILE_FLAG="--debug"
UNIVERSAL_SIM=0

usage() {
  sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'
}

die() {
  echo "ios-build-xcframework: $*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --target)
      shift
      [ "$#" -gt 0 ] || die "--target requires a value"
      TARGET_MODE="$1"
      ;;
    --debug)
      PROFILE_FLAG="--debug"
      ;;
    --release)
      PROFILE_FLAG="--release"
      ;;
    --universal-sim)
      UNIVERSAL_SIM=1
      ;;
    --out)
      shift
      [ "$#" -gt 0 ] || die "--out requires a value"
      OUT_DIR="$1"
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1 (pass --help for usage)"
      ;;
  esac
  shift
done

RUNE_ROOT="$(cargo metadata --manifest-path "$MANIFEST_PATH" --format-version 1 | python3 -c '
import json, sys, pathlib
for p in json.load(sys.stdin)["packages"]:
    if p["name"] == "rune":
        print(pathlib.Path(p["manifest_path"]).parents[2])
        break
')"

[ -n "$RUNE_ROOT" ] || die "could not locate package 'rune' via cargo metadata"
[ -f "$RUNE_ROOT/scripts/ios-lib" ] || die "missing $RUNE_ROOT/scripts/ios-lib"
[ -d "$RUNE_ROOT/ios/RuneView" ] || die "missing $RUNE_ROOT/ios/RuneView"

# Ensure Rune's scripts/ios-lib resolves built staticlibs from Normie's target dir.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

mkdir -p "$OUT_DIR"

# Stage RuneView without RuneView.xcframework so RuneView/Package.swift links against
# NormieCore.xcframework directly in Normie.xcodeproj.
rm -rf "$OUT_DIR/RuneView"
cp -R "$RUNE_ROOT/ios/RuneView" "$OUT_DIR/RuneView"
rm -rf "$OUT_DIR/RuneView/RuneView.xcframework"

IOS_LIB_ARGS=(
  "$REPO_ROOT/crates/normie-ios"
  --manifest-path "$MANIFEST_PATH"
  --name NormieCore
  --headers "$REPO_ROOT/crates/normie-ios/include"
  --target "$TARGET_MODE"
  "$PROFILE_FLAG"
  --out "$OUT_DIR"
)
if [ "$UNIVERSAL_SIM" -eq 1 ]; then
  IOS_LIB_ARGS+=(--universal-sim)
fi

bash "$RUNE_ROOT/scripts/ios-lib" "${IOS_LIB_ARGS[@]}"

echo "Staged RuneView: $OUT_DIR/RuneView"
echo "Staged NormieCore.xcframework: $OUT_DIR/NormieCore.xcframework"
