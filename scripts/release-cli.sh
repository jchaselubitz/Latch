#!/usr/bin/env bash
# Build the distributable Latch payload: CLI, remote helper, and latchd.
#
# Usage: scripts/release-cli.sh [target]
#
# Set LATCH_CODESIGN_IDENTITY to sign the binaries before they are archived.
# Set LATCH_NOTARY_PROFILE to notarize the signed ZIP. When those variables
# are unset, this script loads them from the repository .env.
set -euo pipefail

repo_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_dir"
# shellcheck source=release-env.sh
source "$repo_dir/scripts/release-env.sh"
load_release_signing_env "$repo_dir"

# Apple Silicon is the only released target.
target="${1:-aarch64-apple-darwin}"
if [[ "$target" != "aarch64-apple-darwin" ]]; then
  echo "Unsupported release target: $target" >&2
  exit 1
fi

version="$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' Cargo.toml)"
if [[ -z "$version" ]]; then
  echo "Could not read the workspace version from Cargo.toml" >&2
  exit 1
fi

if [[ -n "${LATCH_RELEASE_TAG:-}" && "$LATCH_RELEASE_TAG" != "v$version" ]]; then
  echo "Release tag $LATCH_RELEASE_TAG does not match workspace version v$version" >&2
  exit 1
fi

output_dir="${LATCH_RELEASE_DIR:-dist}"
archive_name="latch-${version}-${target}.zip"
archive_path="$output_dir/$archive_name"
stage_dir="$output_dir/.stage-$target"

cargo build --locked --release --package latch --package latch-remote --package latchd --target "$target"

rm -rf "$stage_dir"
mkdir -p "$stage_dir"
cp "target/$target/release/latch" "$stage_dir/latch"
cp "target/$target/release/latch-remote" "$stage_dir/latch-remote"
cp "target/$target/release/latchd" "$stage_dir/latchd"

# Refuse a mixed-version archive before it reaches signing/notarization. The
# updater repeats these checks after extraction because an archive is the unit
# of distribution, but catching a bad staging directory here makes the release
# failure immediate and target-specific.
"$stage_dir/latch" --version | grep -F " $version" >/dev/null
"$stage_dir/latch-remote" --version | grep -F " $version" >/dev/null
"$stage_dir/latchd" version | grep -Fx "latchd $version protocol 1" >/dev/null
printf '{"formatVersion":1,"version":"%s","target":"%s","binaries":["latch","latch-remote","latchd"]}\n' \
  "$version" "$target" > "$stage_dir/latch-payload.json"

if [[ -n "${LATCH_CODESIGN_IDENTITY:-}" ]]; then
  codesign --force --options runtime --timestamp --sign "$LATCH_CODESIGN_IDENTITY" "$stage_dir/latch"
  codesign --force --options runtime --timestamp --sign "$LATCH_CODESIGN_IDENTITY" "$stage_dir/latch-remote"
  codesign --force --options runtime --timestamp --sign "$LATCH_CODESIGN_IDENTITY" "$stage_dir/latchd"
  codesign --verify --strict --verbose=2 "$stage_dir/latch"
  codesign --verify --strict --verbose=2 "$stage_dir/latch-remote"
  codesign --verify --strict --verbose=2 "$stage_dir/latchd"
fi

mkdir -p "$output_dir"
archive_path="$(cd "$output_dir" && pwd -P)/$archive_name"
rm -f "$archive_path"
(cd "$stage_dir" && /usr/bin/zip -q -X "$archive_path" latch latch-remote latchd latch-payload.json)

if [[ -n "${LATCH_NOTARY_PROFILE:-}" ]]; then
  : "${LATCH_CODESIGN_IDENTITY:?LATCH_NOTARY_PROFILE requires LATCH_CODESIGN_IDENTITY}"
  xcrun notarytool submit "$archive_path" --keychain-profile "$LATCH_NOTARY_PROFILE" --wait
fi

rm -rf "$stage_dir"

checksum="$(shasum -a 256 "$archive_path" | awk '{print $1}')"
printf '%s  %s\n' "$checksum" "$archive_name" > "$archive_path.sha256"
printf '%s\n' "$archive_path"
