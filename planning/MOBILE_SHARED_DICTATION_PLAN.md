# Shared dictation for Latch Mobile

Mission coo:1472. Goal: Latch Mobile's chat composer gets the same on-device
dictation as Overlord Mobile. Both apps read one copy of the Parakeet model
from a shared App Group, so a phone with both apps stores the model once.

## What exists today

### Overlord Mobile (`OverlordMobile/Overlord`)

| Piece | File | Notes |
| --- | --- | --- |
| Session state machine | `Lib/BatchDictationService.swift` (`DictationService`) | `idle → preparing → listening → transcribing → idle/unavailable`. It records the whole utterance, then transcribes once. It appends the result to the draft and never sends it. It also publishes the mic level for the button pulse. |
| Capture | `Lib/LocalAudioRecorder.swift` (`TemporaryAudioRecorder`) | `AVAudioRecorder` writes 16 kHz mono PCM to a temporary `.caf` file. The file is deleted after transcription. |
| Engine boundary | `Lib/BatchTranscriptionEngine.swift` | Has the `BatchTranscriptionEngine` protocol, the Parakeet-first selector with Apple fallback, `DictationError`, and `DictationTranscriptAppender`. |
| Parakeet engine | `Lib/ParakeetBatchTranscriptionEngine.swift` | FluidAudio 0.18.4, TDT-CTC 110M, CPU+ANE. Loads from **`Resources/ParakeetTDTCTC110M.bundle` (217 MB bundled in the app)**. Runs transcriptions one at a time on the shared `AsrManager`. |
| Apple fallback | `Lib/AppleBatchTranscriptionEngine.swift`, `SpeechTranscriptAccumulator.swift`, `SpeechModelBuilder.swift` | `SFSpeechRecognizer` on device, with contextual strings and a custom language model. It asks for speech permission only after the mic closes. |
| Vocabulary repair | `TranscriptRepair.swift`, `ProjectVocabulary.swift`, `SpeechVocabularyStore.swift`, `CustomVocabularyStore.swift`, `Resources/DeveloperVocabulary.json` | Fixes known mishearings in the output of either engine. The vocabulary is Overlord-specific: project names and custom terms. |
| UI | `Views/Compose/DictationMicButton.swift`, `ComposerRecordBar.swift`, `Lib/MicPressInteraction.swift` | Overlord design system. Overlord's Latch live chat (`LiveChatComposerBar`) already uses this. |

### The shared package already exists but nothing uses it yet

`OverlordMobile/Packages/OverlordTranscription` (commit `646bd8b`). It now lives in its own repo as **DictationKit** (`Cooperativ/DictationKit`, package and product `DictationKit`):

- `ParakeetModelStore` downloads the pinned release from Hugging Face. The
  release is FluidInference revision `9bc92ea…`: 16 files, about 227 MB, each
  SHA-256 checked. It installs to
  `<group.overlord.dictation>/Library/Application Support/ParakeetTDTCTC110M/<revision>/`.
  A `flock` file stops two processes installing at once. The files download
  into a `.partial` folder that is excluded from backup, then one atomic
  rename publishes it. `allowDownload: false` returns the model only if it is
  already installed.
- `ParakeetTranscriber` provides `prepare(allowDownload:)` and
  `transcribe(recordingAt:)`.
- I checked the bundled model against the package's pins (`parakeet_vocab.json`,
  `Decoder…/weight.bin`). They are **byte-identical**, so switching sources
  does not change accuracy.

What is missing:

- The Overlord app target does not link the package. It links FluidAudio
  directly and loads the bundled model. The package README says
  "Overlord Mobile links the package", which is not true yet.
- Both app targets declare `group.overlord.dictation`. Device builds
  also need provisioning profiles that include the group.
- `ParakeetTranscriber` does not run transcriptions one at a time, unlike the
  app's engine. FluidAudio's `AsrManager` keeps one progress session across
  awaits, so this has to be ported before the switch.

### Latch Mobile (`Latch/apps/LatchMobile`)

- The composer is `App/LatchMobile/Conversation/ConversationComposer.swift`:
  the `+` menu, the field and Send/Stop. There is no mic. The draft is a
  `Binding<String>`, which fits the "append to draft" model.
- Bundle `com.overlord.latch.ios`, team `X84RPB4674`. This is the same
  team as Overlord (`io.cooperativ.overlord.swift`), so the two apps can share
  an App Group.
- `Info.plist` has no microphone or speech usage descriptions.
- `LatchMobileKit` is vendored into Overlord Mobile, so it must stay free of
  audio code. Dictation belongs to the Latch **app target** only.

## The point that matters most

Sharing saves space only if **Overlord stops bundling the model**. If
Overlord keeps the 217 MB bundle and Latch downloads 227 MB into the group, a
phone with both apps still stores two copies. Overlord could copy its bundled
model into the group, but that is still two copies on disk. The model has to
leave Overlord's bundle and be downloaded into the group, just as Latch will
do. The Overlord app also gets about 217 MB smaller.

The cost: until the download finishes, a fresh Overlord install uses Apple
on-device recognition. The selector already handles this fallback, so first
use still works with no model on the phone.

## Plan

### Phase 0: Apple Developer setup (human)

1. Register the App Group `group.overlord.dictation` under team
   X84RPB4674.
2. Enable it on the App IDs `io.cooperativ.overlord.swift` and
   `com.overlord.latch.ios`. Leave extensions out: the watch, share and
   notification extensions don't dictate.
3. Regenerate the provisioning profiles, or let automatic signing do it.

### Phase 1: make the package the shared dictation core (OverlordMobile)

In the `DictationKit` repo, grow the package
from "model store + transcriber" into everything both apps need below the UI:

1. Move these into the package and make them `public`, with no Overlord
   imports:
   - `BatchTranscriptionEngine`, `TranscriptionEngineIdentifier`,
     `DictationError`, `DictationErrorCategory`,
     `DictationTranscriptAppender`, `BatchTranscriptionEngineSelecting`
     and the default selector
   - `TemporaryAudioRecorder` and `LocalAudioCapturing`. Pass in the file-name
     prefix and the audio-session queue label.
   - `DictationService`, with the logger subsystem passed in. Keep the
     `vocabularyRepairer` closure as the injection point.
   - `AppleBatchTranscriptionEngine`, `SpeechTranscriptAccumulator` and
     `SpeechModelBuilder`. Contextual strings and the custom language-model
     source come from a provider protocol. Overlord supplies its vocabulary;
     Latch supplies none at first.
   - `TranscriptRepair`, the mechanism only. Overlord keeps its vocabulary
     stores and `DeveloperVocabulary.json` in the app.
2. Replace `ParakeetBatchTranscriptionEngine` with a package engine built on
   `ParakeetTranscriber` and `ParakeetModelStore`. Port the one-at-a-time
   transcription chain and the cancellation handling.
3. **Never download while recording.** The engine's `prepare()` used during
   dictation calls `modelDirectory(allowDownload: false)`. If the model is
   missing, it throws `.downloadRequired`, which maps to `.modelMissing`, and
   the selector falls back to Apple. A 227 MB download never starts behind a
   mic tap.
4. Add an `@Observable` `ParakeetModelInstaller` for the explicit download.
   It has these states: `notInstalled`, `downloading(progress)`, `installed`
   and `failed`.
   - Report progress per file and per byte.
   - Default to Wi-Fi only (`allowsExpensiveNetworkAccess = false`), with a
     user override.
   - Give up on a held lock after a bounded time. If iOS suspends one app
     mid-install, its `flock` stays held and the other app's current wait loop
     never ends. The waiter should stop, report "Installing in another app",
     and retry on the next attempt.
   - Treat a revision folder as installed only when a marker file is present.
     Write the marker last, then rename.
   - Garbage-collect older revision folders only when the installer has just
     published a newer revision that both apps pin. That rule belongs in the
     package README.
5. Unit-test the package in `swift test` on macOS:
   - lock contention, checksum mismatch and atomic publish, with a stubbed
     `URLSession`
   - the selector falling back when the model is missing
   - the `DictationService` phase machine, with a fake recorder and engine.
     The existing tests in `OverlordTests` can move here.

### Phase 2: switch Overlord Mobile to the package

1. Link the package to the `Overlord` target. Remove the direct FluidAudio
   package reference; the package brings it in.
2. Add `group.overlord.dictation` to `Overlord.entitlements`.
3. Delete `Resources/ParakeetTDTCTC110M.bundle`, remove it from the
   resources build phase, and update `ThirdPartyNotices.txt`.
4. Add an "Offline dictation model" row to Settings: status, size,
   Download/Cancel, and a Wi-Fi-only toggle. Start the download once on
   Wi-Fi after the first dictation that fell back, so existing users get
   Parakeet back without searching for the setting.
5. Re-point `DictationMicButton` and the composers at the package's
   `DictationService`. No UI change.
6. Fix the package README: list both apps and the shared group.

### Phase 3: getting the package into Latch

Latch is a separate repository and has its own CI. Options:

| Option | Verdict |
| --- | --- |
| **A. Move the package to its own Git repo** (done locally: `Cooperativ/DictationKit`) and depend on a tagged version from both apps | **Recommended.** Each app pins one version, so neither repo builds from the other's working tree. The package is small: pure Swift plus FluidAudio. |
| B. Local relative path `../../../OverlordMobile/Packages/...` | Works only when the two checkouts sit side by side, so it fails in CI and in any other clone. Not recommended. |
| C. Vendor a checksummed snapshot into Latch, as Overlord does with `Vendor/LatchMobile` | Workable. It needs a sync script and checksums. Use this if a new repo is unwanted. |

If the Latch repo is public, its package dependency must be public too, or
public builds need dictation off. That choice belongs with option A.

### Phase 4: Latch Mobile integration

1. Add the dependency to the **LatchMobile app target only**. Leave out
   `LatchMobileKit` and `LatchNotificationService`.
2. Entitlements (`LatchMobile.entitlements`): add
   `com.apple.security.application-groups = [group.overlord.dictation]`.
3. `Info.plist`: add `NSMicrophoneUsageDescription`. Suggested text: "Latch
   uses the microphone to dictate messages. Audio stays on this iPhone." Also
   add `NSSpeechRecognitionUsageDescription`, which the Apple fallback needs.
4. Composer (`ConversationComposer.swift`):
   - Add a `ConversationDictationButton` between the field and Send. It is
     built from the existing `FloatingControl(shape: .circle, size: 48)` so it
     matches the Latch style. It pulses with `inputLevel`, shows a spinner
     while preparing or transcribing, and shows `mic.slash` when unavailable.
     Accessibility identifier: `conversation.composer.dictate`.
   - Own one `DictationService` per conversation screen (`@State`). Call
     `start(appendingTo: draft, updateDraft: { draft = $0 })`.
   - Reset it on disappear and when the session changes.
   - While listening, hide Send so Stop-recording is the primary action. Keep
     Send disabled while transcribing.
   - Dictation never sends and works offline. It is local, so it doesn't
     depend on the Mac link. Show its errors and fallback notices through the
     existing `ConversationSendNoticeView` line.
   - Keep the field width at accessibility sizes. The fourth control may move
     into the `+` menu at the largest Dynamic Type sizes.
5. Settings (`SettingsView.swift`): add a "Dictation" section with the same
   installer row as Overlord. The text should say that the model is shared
   with Overlord, so whichever app downloads it first saves the space for the
   other.
6. Vocabulary (later): Latch could feed session folder names, slash commands
   and agent names into the repair and contextual-strings providers. Leave
   them empty in the first version.
7. Verify headlessly as with earlier Latch work: build for the simulator, use
   a harness and take a `simctl` screenshot. The simulator has no real
   microphone, so the plan is:
   - inject a fake recorder through an environment flag
   - check the composer states in screenshots
   - test real recognition on a device.

### Phase 5: verify on a device with both apps

1. On a clean phone, install Overlord and download the model. Install Latch:
   its Settings show "Installed" with no network use, and dictation uses
   Parakeet.
2. Reverse the order: Latch downloads first and Overlord reuses the model.
3. Delete one app. The other keeps the model, because iOS removes a group
   container only with the last app in the group.
4. Start the download in both apps at once. One installs and the other waits,
   then reuses the model. Then background the installing app mid-download:
   the other app gives up after the timeout instead of waiting forever.
5. Check storage in Settings → General → iPhone Storage. The group container
   holds about 227 MB, and neither app bundle has the model.

## Risks and decisions for the PM

- **First-run quality in Overlord.** Users who just installed get Apple
  recognition until the download finishes. The automatic Wi-Fi download
  shortens that window.
- **Runtime dependency on Hugging Face.** Both apps download from
  `huggingface.co` at the pinned revision. Every file is checked, so a change
  upstream causes a failed install, never a wrong model. A self-hosted mirror
  (R2 or S3) would remove the dependency and needs only a `downloadBase`
  change.
- **Moving to a new model revision.** The store is keyed by revision. If the
  two apps ship different pins, the phone keeps two copies until both update.
  Bump the pin in both apps in the same release cycle.
- **Memory.** Each process loads its own `AsrManager` while dictating. Only
  the files on disk are shared. This is acceptable because iOS rarely keeps
  both apps in the foreground.

## Order of work

1. Phase 0 (human). Phase 1 can run alongside it, because the package
   builds without signing.
2. Phase 1, then Phase 2, in OverlordMobile. Ship Overlord first, so the
   shared model is already on users' phones.
3. Phase 3: decide where the package lives.
4. Phase 4, then Phase 5, in Latch.
