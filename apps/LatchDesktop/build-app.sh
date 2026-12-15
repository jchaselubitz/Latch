#!/bin/bash
set -euo pipefail

desktop_dir="$(cd "$(dirname "$0")" && pwd)"
repo_dir="$(cd "$desktop_dir/../.." && pwd)"

# SwiftUI executable packages require the full Xcode toolchain. With only the
# Command Line Tools selected, SwiftPM currently reports a misleading generic
# "Unknown error parsing property list" while initializing its build system.
if ! xcodebuild -version >/dev/null 2>&1; then
    cat >&2 <<'EOF'
Latch Desktop requires the full Xcode toolchain, but the active developer
directory is Command Line Tools (or Xcode is not installed).

Install Xcode, complete its first-launch setup, then select it with:
  sudo xcode-select --switch /Applications/Xcode.app/Contents/Developer
EOF
    exit 1
fi

# Apple Silicon only. The CLI is a separate release asset and is never copied
# into the application bundle. Keep a dedicated scratch path so SwiftPM does
# not wipe the assembled .app.
arm64_build_dir="$desktop_dir/.build/arm64-release"
rm -rf -- "$arm64_build_dir"

# SwiftPM links with the deployment target as the SDK version too, so the
# binary would claim it was built against macOS 13 and AppKit would draw it
# with the pre-Tahoe appearance. Record the SDK it was really built with so
# macOS 26 and later give the window Liquid Glass.
sdk_version="$(xcrun --sdk macosx --show-sdk-version)"
swift build --package-path "$desktop_dir" -c release --arch arm64 --scratch-path "$arm64_build_dir" \
    -Xlinker -platform_version -Xlinker macos -Xlinker 13.0 -Xlinker "$sdk_version"

arm64_bin_dir="$(swift build --package-path "$desktop_dir" -c release --arch arm64 --scratch-path "$arm64_build_dir" --show-bin-path)"
app_dir="$desktop_dir/.build/release/Latch.app"
contents_dir="$app_dir/Contents"

rm -rf -- "$app_dir"
mkdir -p "$contents_dir/MacOS" "$contents_dir/Resources" "$contents_dir/Helpers"
install -m 0755 "$arm64_bin_dir/LatchDesktop" "$contents_dir/MacOS/LatchDesktop"
install -m 0755 "$arm64_bin_dir/LatchUninstall" "$contents_dir/Helpers/LatchUninstall"
archs="$(lipo -archs "$contents_dir/MacOS/LatchDesktop")"
if [[ "$archs" != "arm64" ]]; then
    echo "Expected an arm64-only LatchDesktop binary, got: $archs" >&2
    exit 1
fi
install -m 0644 "$desktop_dir/Info.plist" "$contents_dir/Info.plist"

# Build a complete, native macOS icon set from the Latch app icon. Supplying
# every standard representation keeps the Dock, Finder, and high-density
# displays sharp instead of asking macOS to scale a single image.
iconset_dir="$desktop_dir/.build/Latch.iconset"
rm -rf -- "$iconset_dir"
mkdir -p "$iconset_dir"
icon_source="$desktop_dir/Assets/latch-appicon.png"
for icon_size in 16 32 128 256 512; do
    sips --resampleHeightWidth "$icon_size" "$icon_size" "$icon_source" \
        --out "$iconset_dir/icon_${icon_size}x${icon_size}.png" >/dev/null
done
for icon_size in 16 32 128 256 512; do
    doubled_size=$((icon_size * 2))
    sips --resampleHeightWidth "$doubled_size" "$doubled_size" "$icon_source" \
        --out "$iconset_dir/icon_${icon_size}x${icon_size}@2x.png" >/dev/null
done
iconutil --convert icns "$iconset_dir" --output "$contents_dir/Resources/Latch.icns"
rm -rf -- "$iconset_dir"

# These monochrome images are marked as a template at runtime so macOS adapts
# them automatically to light and dark menu bars.
install -m 0644 "$desktop_dir/Assets/latch-glyph.png" \
    "$contents_dir/Resources/latch-glyph.png"
install -m 0644 "$desktop_dir/Assets/latch-glyph@2x.png" \
    "$contents_dir/Resources/latch-glyph@2x.png"

# The app's in-place updater compares CFBundleShortVersionString with the
# newest published release, so a bundle that ships the placeholder version in
# the source plist would offer itself an update forever. Stamp the workspace
# version in before signing — Info.plist is covered by the signature.
version="$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' "$repo_dir/Cargo.toml")"
if [[ -z "$version" ]]; then
    echo "Could not read the workspace version from Cargo.toml" >&2
    exit 1
fi
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$contents_dir/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $version" "$contents_dir/Info.plist"

if [[ -n "${LATCH_CODESIGN_IDENTITY:-}" ]]; then
    codesign --force --options runtime --timestamp \
        --sign "$LATCH_CODESIGN_IDENTITY" "$contents_dir/Helpers/LatchUninstall"
    codesign --force --options runtime --timestamp \
        --entitlements "$desktop_dir/LatchDesktop.entitlements" \
        --sign "$LATCH_CODESIGN_IDENTITY" "$app_dir"
    codesign --verify --strict --verbose=2 "$app_dir"
fi

if [[ -n "${LATCH_NOTARY_PROFILE:-}" ]]; then
    if [[ -z "${LATCH_CODESIGN_IDENTITY:-}" ]]; then
        echo "LATCH_NOTARY_PROFILE requires LATCH_CODESIGN_IDENTITY" >&2
        exit 1
    fi

    # notarytool accepts archives, not bare app bundles.  Recreate the archive
    # after stapling so the distributed copy includes the notarization ticket.
    archive_path="${LATCH_APP_ARCHIVE:-$repo_dir/dist/Latch-macos.zip}"
    mkdir -p "$(dirname "$archive_path")"
    rm -f -- "$archive_path"
    ditto -c -k --keepParent "$app_dir" "$archive_path"
    xcrun notarytool submit "$archive_path" \
        --keychain-profile "$LATCH_NOTARY_PROFILE" --wait
    xcrun stapler staple "$app_dir"
    xcrun stapler validate "$app_dir"
    codesign --verify --strict --verbose=2 "$app_dir"
    spctl --assess --type execute --verbose=4 "$app_dir"
    rm -f -- "$archive_path"
    ditto -c -k --keepParent "$app_dir" "$archive_path"
    echo "$archive_path"
fi

echo "$app_dir"
