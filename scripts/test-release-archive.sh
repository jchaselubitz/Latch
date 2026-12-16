#!/usr/bin/env bash
# Verify the coordinated three-binary CLI archive produced by release-cli.sh.
set -euo pipefail

repo_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=release-env.sh
source "$repo_dir/scripts/release-env.sh"

archive="${1:?usage: scripts/test-release-archive.sh ARCHIVE TARGET}"
target="${2:?usage: scripts/test-release-archive.sh ARCHIVE TARGET}"
version="$(workspace_version "$repo_dir")"
work_dir="$(mktemp -d "${TMPDIR:-/tmp}/latch-release-test.XXXXXX")"
trap 'rm -rf -- "$work_dir"' EXIT

unzip -Z1 "$archive" | LC_ALL=C sort > "$work_dir/members"
printf '%s\n' latch-payload.json "${RELEASE_BINARIES[@]}" | LC_ALL=C sort > "$work_dir/expected"
cmp "$work_dir/expected" "$work_dir/members"

ditto -x -k "$archive" "$work_dir/payload"
/usr/bin/python3 -c 'import json,sys; p=json.load(open(sys.argv[1])); assert p == {"formatVersion":1,"version":sys.argv[2],"target":sys.argv[3],"binaries":sys.argv[4:]}' \
  "$work_dir/payload/latch-payload.json" "$version" "$target" "${RELEASE_BINARIES[@]}"
"$work_dir/payload/latch" --version | grep -Fx "latch $version"
"$work_dir/payload/latch-remote" --version | grep -Fx "latch-remote $version"
"$work_dir/payload/latchd" version | grep -Fx "latchd $version protocol 1"
printf 'verified three-binary release payload %s for %s\n' "$version" "$target"
