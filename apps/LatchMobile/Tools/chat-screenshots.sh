#!/bin/bash
# Draws the chat scenes shared with Overlord Mobile in the simulator and saves a
# screenshot of each: phone and split iPad, light and dark, the default and the
# largest text size.
#
#   Tools/chat-screenshots.sh --out DIR [--app PATH] [--phone UDID] [--ipad UDID]
#       [--theme "matched shipping"] [--scenes "prose form"]
#
# Without --app it builds the Debug app first. Without --phone or --ipad it
# creates a simulator and deletes it afterwards; a simulator that is passed in
# is left booted, with its appearance and text size back at the defaults.
#
# "matched" draws every app with ChatKit's own colors and the system fonts, so
# the pictures can be compared across the apps with ChatKit's
# Scripts/compare-screenshots.swift. "shipping" is the app's own look.
#
# The scenes are the "screenshots" of PreviewConversations.json, which must be
# the same file in both apps.
set -euo pipefail

cd "$(dirname "$0")/.."
bundle=com.overlord.latch.ios
surfaces="latch"
scenes="prose code draft queue permission question form"
themes="matched shipping"
app= out= phone= ipad= pins= created=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --app) app=$2 ;;
    --out) out=$2 ;;
    --phone) phone=$2 ;;
    --ipad) ipad=$2 ;;
    --theme) themes=$2 ;;
    --scenes) scenes=$2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift 2
done
[[ -n $out ]] || { sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
mkdir -p "$out"
out=$(cd "$out" && pwd)

restore_pins() {
  [[ -z $pins ]] || mv -f "$out/Package.resolved" "$pins"
  pins=
}
cleanup() {
  restore_pins
  for device in ${created[@]+"${created[@]}"}; do
    xcrun simctl shutdown "$device" 2>/dev/null || true
    xcrun simctl delete "$device"
  done
}
trap cleanup EXIT

if [[ -z $app ]]; then
  # Building without DictationKit drops it from the committed pins.
  pins=App/LatchMobile.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved
  cp "$pins" "$out/Package.resolved"
  LATCH_DICTATIONKIT=0 xcodebuild build -quiet -project App/LatchMobile.xcodeproj -scheme LatchMobile \
    -destination 'generic/platform=iOS Simulator' -derivedDataPath "$out/build" \
    CODE_SIGNING_ALLOWED=NO
  app="$out/build/Build/Products/Debug-iphonesimulator/Latch.app"
  restore_pins
fi
if [[ -z $phone ]]; then
  phone=$(xcrun simctl create "chat screenshots phone" "iPhone 17"); created+=("$phone")
fi
if [[ -z $ipad ]]; then
  ipad=$(xcrun simctl create "chat screenshots iPad" "iPad Pro 11-inch (M4)"); created+=("$ipad")
fi

# A picture is kept once two in a row are the same, so nothing is caught
# mid-animation. An app that has not drawn yet looks still too, so a picture
# this small, with only the status bar on it, does not count.
blank_bytes=120000
unsettled=0
capture() {
  local device=$1 file=$2 last= now
  for _ in $(seq 1 40); do
    sleep 0.7
    xcrun simctl io "$device" screenshot "$file" >/dev/null 2>&1
    now=$(shasum < "$file")
    [[ $now == "$last" && $(stat -f %z "$file") -gt $blank_bytes ]] && return
    last=$now
  done
  echo "never settled: $file" >&2
  unsettled=1
}

for kind in phone ipad; do
  device=${!kind}
  column=full; [[ $kind == ipad ]] && column=split
  xcrun simctl boot "$device" 2>/dev/null || true
  xcrun simctl bootstatus "$device" >/dev/null
  xcrun simctl install "$device" "$app"
  xcrun simctl status_bar "$device" override --time 9:41 --batteryState charged --batteryLevel 100
  for appearance in light dark; do
    xcrun simctl ui "$device" appearance $appearance
    for size in large accessibility-extra-extra-extra-large; do
      xcrun simctl ui "$device" content_size $size
      label=default; [[ $size == large ]] || label=largest
      for theme in $themes; do for surface in $surfaces; do for scene in $scenes; do
        xcrun simctl terminate "$device" $bundle 2>/dev/null || true
        xcrun simctl launch "$device" $bundle \
          -ChatScreenshot "$scene" -ChatScreenshotSurface "$surface" \
          -ChatScreenshotTheme "$theme" -ChatScreenshotColumn "$column" >/dev/null
        capture "$device" "$out/$theme-$kind-$appearance-$label-$scene-$surface.png"
      done; done; done
    done
  done
  xcrun simctl terminate "$device" $bundle 2>/dev/null || true
  xcrun simctl ui "$device" appearance light
  xcrun simctl ui "$device" content_size large
  xcrun simctl status_bar "$device" clear
done
echo "saved to $out"
exit $unsettled
