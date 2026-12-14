# LatchDictation

The only part of Latch Mobile that knows DictationKit, the private package
for on-device dictation that Latch and Overlord Mobile share. Only the
LatchMobile app target links it. LatchMobileKit, LatchNotificationService and
`apps/LatchMobile/Package.swift` never depend on DictationKit.

| Build | What it resolves | Composer | Settings |
| --- | --- | --- | --- |
| Default | DictationKit at the exact pin below, plus FluidAudio 0.18.4 | mic, record bar | Dictation section |
| Public (opt-out, CI) | nothing private | no mic | no Dictation section |

DictationKit is on by default, so opening `App/LatchMobile.xcodeproj` and
building gives the mic. That needs git read access to
`cooperativ-labs/DictationKit` (see below). Without access, opt out.

## Pin

`https://github.com/cooperativ-labs/DictationKit.git` at revision
`47295f036f6755bb29543ca8ada18b510228eaad` (DictationKit v0.1.0). The pin is
`dictationKitRevision` in `Package.swift`. Change it only together with
Overlord Mobile's pin, because both apps install one shared copy of the speech
model per DictationKit model revision. When a `vX.Y.Z` tag of the same code
exists, you can switch to `exact:` that tag.

## Access

Give git read access to `cooperativ-labs/DictationKit` with your own
credentials, for example `gh auth setup-git`, the osxkeychain helper, or an
SSH key with a `url.git@github.com:.insteadOf https://github.com/` rule in
your global git config. Keep credentials out of this repository. In Xcode,
adding your GitHub account under Settings › Accounts also works. In CI, put
a read-only token in the runner's git config or credential helper from a
secret.

## Default (DictationKit) build

In Xcode, open `App/LatchMobile.xcodeproj` (or
`App/LatchMobileDictation.xcworkspace`) and build. If Xcode resolved packages
while dictation was off, use File › Packages › Reset Package Caches.

From the command line, `apps/LatchMobile/Tools/build-dictation.sh` checks
access first and builds with `-scmProvider system`, so SwiftPM uses the same
git credential helpers:

```sh
apps/LatchMobile/Tools/build-dictation.sh                    # Debug, iOS Simulator
apps/LatchMobile/Tools/build-dictation.sh -destination 'generic/platform=iOS' \
  -configuration Release archive -archivePath build/Latch.xcarchive
```

## Public build (opt-out)

You need no access. Xcode's package-resolution service may not forward shell
environment variables to the manifest, so CI also uses the ignored opt-out file:

```sh
touch apps/LatchMobile/Dictation/DictationKit.disabled
LATCH_DICTATIONKIT=0 xcodebuild -project apps/LatchMobile/App/LatchMobile.xcodeproj \
  -scheme LatchMobile -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO build
```

In Xcode, run `touch apps/LatchMobile/Dictation/DictationKit.disabled` (the
file is git-ignored), then use File › Packages › Resolve Package Versions.
Remove the file to turn dictation back on. The `LATCH_DICTATIONKIT` compile
condition stops a DictationKit module left over from an earlier build from
turning on a public build.

The app ID `com.overlord.latch.ios` (team X84RPB4674) carries the App Group
`group.overlord.dictation`. That is where DictationKit keeps the model shared
with Overlord Mobile.

## Debug harness

Debug builds accept `-DictationHarness gallery | gallery-large | idle |
listening | transcribing | unavailable | fallback | settings`. The harness
shows the composer states with a fake service and needs no microphone or Mac.
Release builds do not compile it.
