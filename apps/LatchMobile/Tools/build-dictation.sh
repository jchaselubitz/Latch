#!/usr/bin/env bash
# Builds Latch Mobile with the private DictationKit package.
#
#   apps/LatchMobile/Tools/build-dictation.sh [xcodebuild arguments...]
#
# Needs read access to github.com/cooperativ-labs/DictationKit through your
# own git credentials (SSH agent, the osxkeychain helper or `gh auth
# setup-git`). Nothing here stores or prints a credential. Without arguments
# it builds Debug for the iOS Simulator; pass your own destination,
# configuration or action to override. See apps/LatchMobile/Dictation/README.md.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
url="https://github.com/cooperativ-labs/DictationKit.git"
revision="$(sed -n 's/^let dictationKitRevision = "\([0-9a-f]*\)"$/\1/p' "$here/Dictation/Package.swift")"

if ! GIT_TERMINAL_PROMPT=0 git ls-remote "$url" >/dev/null 2>&1; then
    echo "error: cannot read $url with your git credentials." >&2
    echo "Public builds need no access: build LatchMobile.xcodeproj instead." >&2
    exit 1
fi
echo "DictationKit $revision"

export LATCH_DICTATIONKIT=1
if [ "$#" -eq 0 ]; then
    set -- -destination 'generic/platform=iOS Simulator' build
fi
# -scmProvider system: SwiftPM uses git and its credential helpers, the same
# ones the access check above used.
exec xcodebuild \
    -workspace "$here/App/LatchMobileDictation.xcworkspace" \
    -scheme LatchMobile \
    -scmProvider system \
    "$@"
