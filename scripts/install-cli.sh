#!/usr/bin/env bash
# Install the newest notarized Latch CLI release into ~/.local/bin.
set -euo pipefail

repository="jchaselubitz/Latch"
# The Apple Developer Team ID that signs every Latch release. It is public (it
# appears in `codesign -dvv` of any shipped binary); the APPLE_TEAM_ID secret in
# .github/workflows/release-cli.yml is the source of truth for the value. A
# checksum only proves the archive matches the release it was downloaded
# with, so this pin is what ties the binaries to the Latch publisher.
latch_team_id="X84RPB4674"
latch_binaries=(latch latch-remote latchd)

# Refuses a binary unless it is signed by the Latch Developer ID certificate
# and Gatekeeper accepts it as notarized. `spctl --type execute` rejects every
# bare command-line tool as "not an app", so the assessment uses the `open`
# type with the primary-signature context, which is the Gatekeeper check that
# applies to standalone Mach-O binaries. The requirement must be passed with
# --test-requirement: `--requirement` abbreviates the signing-time
# --requirements option, which `--verify` silently ignores.
verify_publisher() {
    local binary="$1"
    codesign --verify --strict \
        --test-requirement="=anchor apple generic and certificate leaf[subject.OU] = \"$latch_team_id\"" \
        "$binary" &&
        spctl --assess --type open --context context:primary-signature "$binary"
}

verify_payload() {
    local directory="$1" binary
    for binary in "${latch_binaries[@]}"; do
        if ! verify_publisher "$directory/$binary"; then
            echo "$binary is not signed and notarized by the Latch publisher (Team ID $latch_team_id); refusing to install." >&2
            return 1
        fi
    done
}

# CI runs this against freshly built release assets before publishing them.
if [[ "${1:-}" == "--verify-payload" ]]; then
    verify_payload "${2:?usage: install-cli.sh --verify-payload DIRECTORY}"
    exit
fi

if [[ "$(uname -s)" != "Darwin" || "$(uname -m)" != "arm64" ]]; then
    echo "Latch is released for Apple Silicon Macs only." >&2
    exit 1
fi
target="aarch64-apple-darwin"

tag="$(curl -fsSL "https://api.github.com/repos/$repository/releases/latest" |
    sed -nE 's/^[[:space:]]*"tag_name":[[:space:]]*"([^"]+)",?$/\1/p' | head -n 1)"
if [[ ! "$tag" =~ ^v([0-9]+\.[0-9]+\.[0-9]+)$ ]]; then
    echo "Could not determine the newest Latch release." >&2
    exit 1
fi

version="${BASH_REMATCH[1]}"
archive="latch-${version}-${target}.zip"
release_base="https://github.com/$repository/releases/download/$tag"
work_dir="$(mktemp -d "${TMPDIR:-/tmp}/latch-install.XXXXXX")"
trap 'rm -rf -- "$work_dir"' EXIT

curl -fL "$release_base/$archive" -o "$work_dir/$archive"
curl -fL "$release_base/checksums.txt" -o "$work_dir/checksums.txt"
awk -v archive="$archive" '$2 == archive { print }' "$work_dir/checksums.txt" > "$work_dir/archive.sha256"
if [[ ! -s "$work_dir/archive.sha256" ]]; then
    echo "The release checksum does not list $archive." >&2
    exit 1
fi
(cd "$work_dir" && shasum -a 256 -c archive.sha256)
ditto -x -k "$work_dir/$archive" "$work_dir/extracted"
/usr/bin/python3 -c 'import json,sys; p=json.load(open(sys.argv[1])); expected=["latch","latch-remote","latchd"]; assert p == {"formatVersion":1,"version":sys.argv[2],"target":sys.argv[3],"binaries":expected}' \
    "$work_dir/extracted/latch-payload.json" "$version" "$target"
verify_payload "$work_dir/extracted"
"$work_dir/extracted/latch" --version | grep -F " $version"
"$work_dir/extracted/latch-remote" --version | grep -F " $version"
"$work_dir/extracted/latchd" version | grep -Fx "latchd $version protocol 1"
install_dir="$HOME/.local/bin"
mkdir -p "$install_dir"
# Bind the receipt to the real install directory. It is published last, after
# all three verified files are installed, and describes their exact bytes.
/usr/bin/python3 - "$work_dir/extracted" "$install_dir" <<'PYTHON'
import hashlib
import json
import os
import pathlib
import tempfile
import sys

source, directory = map(pathlib.Path, sys.argv[1:])
directory = directory.resolve(strict=True)
managed = ("/usr/bin", "/bin", "/usr/sbin", "/sbin", "/opt/homebrew", "/usr/local/Cellar",
           "/opt/local", "/nix/store")
if any(pathlib.Path(path) == directory or pathlib.Path(path) in directory.parents for path in managed) or any(
    part.endswith(".app") for part in directory.parts
):
    raise SystemExit(f"Use the package manager or app updater for {directory}")
members = ("latch-remote", "latchd", "latch")
receipt_name = ".latch-install-receipt.json"
for name in (*members, receipt_name):
    path = directory / name
    if path.is_symlink() or (path.exists() and not path.is_file()):
        raise SystemExit(f"Unexpected installation target: {path}")

with tempfile.TemporaryDirectory(prefix=".latch-install.", dir=directory) as staging:
    staging = pathlib.Path(staging)
    digests = {}
    for name in members:
        data = (source / name).read_bytes()
        destination = staging / name
        destination.write_bytes(data)
        destination.chmod(0o755)
        digests[name] = hashlib.sha256(data).hexdigest()
    receipt = staging / receipt_name
    with receipt.open("x", encoding="utf-8") as file:
        os.fchmod(file.fileno(), 0o600)
        json.dump({"formatVersion": 1, "directory": str(directory),
                   "entry": "latch", "sha256": digests}, file)
        file.flush()
        os.fsync(file.fileno())
    for name in (*members, receipt_name):
        (staging / name).replace(directory / name)
PYTHON
printf 'Installed Latch %s payload at %s\n' "$version" "$HOME/.local/bin"
printf 'If latch is not on PATH, add $HOME/.local/bin to your shell configuration.\n'
