# LatchDictation

The only part of Latch Mobile that knows DictationKit, the private package
for on-device dictation that Latch and Overlord Mobile share. Only the
LatchMobile app target links it. LatchMobileKit, LatchNotificationService and
`apps/LatchMobile/Package.swift` never depend on DictationKit.

| Build | What it resolves | Composer | Settings |
| --- | --- | --- | --- |
| Public (default, CI) | nothing private | no mic | no Dictation section |
| DictationKit (opt-in) | DictationKit at the exact pin below, plus FluidAudio 0.18.4 | mic, record bar | Dictation section |

## Pin

`https://github.com/cooperativ-labs/DictationKit.git` at revision
`47295f036f6755bb29543ca8ada18b510228eaad` (DictationKit v0.1.0). The pin is
`dictationKitRevision` in `Package.swift`. Change it only together with
Overlord Mobile's pin, because both apps install one shared copy of the speech
model per DictationKit model revision. When a `vX.Y.Z` tag of the same code
exists, you can switch to `exact:` that tag.

## Public build

You need no access. Nothing names the private repository unless you opt in:

```sh
xcodebuild -project apps/LatchMobile/App/LatchMobile.xcodeproj \
  -scheme LatchMobile -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO build
```

## DictationKit build

1. Give git read access to `cooperativ-labs/DictationKit` with your own
   credentials, for example `gh auth setup-git`, the osxkeychain helper, or an
   SSH key with a `url.git@github.com:.insteadOf https://github.com/` rule in
   your global git config. Keep credentials out of this repository. In CI, put
   a read-only token in the runner's git config or credential helper from a
   secret.
2. Build with the script. It checks access, sets `LATCH_DICTATIONKIT=1` and
   builds `App/LatchMobileDictation.xcworkspace` with `-scmProvider system`:

   ```sh
   apps/LatchMobile/Tools/build-dictation.sh                    # Debug, iOS Simulator
   apps/LatchMobile/Tools/build-dictation.sh -destination 'generic/platform=iOS' \
     -configuration Release archive -archivePath build/Latch.xcarchive
   ```

   That workspace keeps its own `Package.resolved` with the private pins. The
   public project's resolved file never sees them.
3. To work in Xcode, run `touch apps/LatchMobile/Dictation/DictationKit.enabled`
   (the file is git-ignored) and open `App/LatchMobileDictation.xcworkspace`.
   Then use File › Packages › Resolve Package Versions. Remove the file to go
   back to the public build. Each build keeps its own DerivedData, and the
   `LATCH_DICTATIONKIT` compile condition stops a DictationKit module left
   over from an enabled build from turning on a public build.

The app ID `com.overlord.latch.ios` (team X84RPB4674) carries the App Group
`group.overlord.dictation`. That is where DictationKit keeps the model shared
with Overlord Mobile.

## Debug harness

Debug builds accept `-DictationHarness gallery | gallery-large | idle |
listening | transcribing | unavailable | fallback | settings`. The harness
shows the composer states with a fake service and needs no microphone or Mac.
Release builds do not compile it.
