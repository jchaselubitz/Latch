#!/usr/bin/env bash
# Notarize the current, already-versioned Latch commit and publish it.
#
# This signs both the CLI archive and the desktop app on this Mac, then
# creates the GitHub release that lists them. It does not bump a version or
# create a commit. Run the version-bump workflow, review and commit it, then
# run this script.
set -euo pipefail

repo_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_dir"
# shellcheck source=release-env.sh
source "$repo_dir/scripts/release-env.sh"
load_release_signing_env "$repo_dir"

version="$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' Cargo.toml)"
if [[ -z "$version" ]]; then
    echo "Could not read the workspace version from Cargo.toml" >&2
    exit 1
fi

tag="v$version"
branch="$(git branch --show-current)"
if [[ -z "$branch" ]]; then
    echo "Refusing to release from a detached HEAD" >&2
    exit 1
fi

if [[ -n "$(git status --porcelain)" ]]; then
    cat >&2 <<'EOF'
Refusing to release with uncommitted changes. Commit the reviewed version bump
and release changes first; this script will tag and push that commit.
EOF
    exit 1
fi

if ! command -v gh >/dev/null 2>&1; then
    echo "The GitHub CLI is required to publish the release." >&2
    exit 1
fi

: "${LATCH_CODESIGN_IDENTITY:?Set a Developer ID Application identity (or add it to .env)}"
: "${LATCH_NOTARY_PROFILE:?Set the notarytool keychain profile (or add it to .env)}"

git fetch origin --tags
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
    echo "Tag $tag already exists locally or on origin" >&2
    exit 1
fi

target="aarch64-apple-darwin"
cli_archive="$repo_dir/dist/latch-$version-$target.zip"
desktop_archive="$repo_dir/dist/Latch-$version-macos.zip"
checksum_file="$repo_dir/dist/checksums.txt"
payload_dir=""

cleanup() {
    if [[ -n "$payload_dir" ]]; then
        rm -rf -- "$payload_dir"
    fi
}
trap cleanup EXIT

"$repo_dir/scripts/release-cli.sh" "$target"
if [[ ! -f "$cli_archive" ]]; then
    echo "CLI release archive was not produced: $cli_archive" >&2
    exit 1
fi

"$repo_dir/scripts/test-release-archive.sh" "$cli_archive" "$target"
payload_dir="$(mktemp -d "${TMPDIR:-/tmp}/latch-release-payload.XXXXXX")"
ditto -x -k "$cli_archive" "$payload_dir"
"$repo_dir/scripts/test-install-verification.sh" "$payload_dir"

# A release build must start with a fresh app bundle. This keeps a bundle from
# an earlier local build from being mistaken for the application being released
# if packaging is interrupted or retried.
app_dir="$repo_dir/apps/LatchDesktop/.build/release/Latch.app"
if [[ -e "$app_dir" ]]; then
    rm -rf -- "$app_dir"
fi

LATCH_APP_ARCHIVE="$desktop_archive" \
    "$repo_dir/apps/LatchDesktop/build-app.sh"
if [[ ! -f "$desktop_archive" ]]; then
    echo "Notarization completed but no desktop archive was produced: $desktop_archive" >&2
    exit 1
fi

cp "$cli_archive.sha256" "$checksum_file"
shasum -a 256 "$desktop_archive" | sed 's|  .*/|  |' >> "$checksum_file"
(cd "$repo_dir/dist" && shasum -a 256 -c checksums.txt)

git tag --annotate "$tag" --message "Latch $version"
git push origin "HEAD:refs/heads/$branch" "refs/tags/$tag"

if ! gh release create "$tag" \
    "$cli_archive" \
    "$desktop_archive" \
    "$checksum_file" \
    --title "Latch $tag" \
    --generate-notes; then
    cat >&2 <<EOF
Tagged $tag, but the GitHub release was not created. Publish the archives with:
  gh release create $tag "$cli_archive" "$desktop_archive" "$checksum_file" --title "Latch $tag" --generate-notes
EOF
    exit 1
fi

printf 'Published %s\n' "$tag"
printf '  %s\n' "$cli_archive"
printf '  %s\n' "$desktop_archive"
printf '  %s\n' "$checksum_file"
