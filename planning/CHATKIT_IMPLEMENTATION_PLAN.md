# ChatKit implementation plan

Engineering plan for coo:1497, built from the approved specification in `planning/SHARED_CHAT_MODULE_PROPOSAL.md` and checked against the code on 12 December 2026: Latch `main` at `88a9e6e`, Overlord Mobile at `fd14ff6`, DictationKit `Package.swift`. Nothing is implemented yet. Revised the same day with the decisions below and the two-step order.

## Decisions

Jake settled these on 12 December 2026.

| Topic | Decision |
| --- | --- |
| Typeface | ChatUI defaults to system fonts. Host apps can optionally supply their own fonts for body text, headings and code. Latch uses the default. Overlord Mobile uses its bundled Inter, Space Grotesk and IBM Plex Mono in objective and freeform chats. Both configurations support Dynamic Type. Font assets and registration belong to the host app. |
| Repository | Public, at `cooperativ-labs/ChatKit`, under the MIT license like Latch. |
| Overlord behavior | Overlord adopts everything the host supports: host-side queuing, withdrawing a queued message, Steer, slash commands and structured forms. Its phone-side queue is deleted. |
| Rollout | A hard cut in Overlord with no fallback switch. A separate Overlord Mobile objective makes the app compatible with ChatKit. |
| Scope | ChatKit covers direct agent chat only: Latch sessions, Overlord objective chats and Overlord freeform chats. Mission creation, the new-chat compose step and the objective feed are not touched. This narrows the specification, which had those three reuse individual components. |
| Approval | Jake develops both apps and approves shared interface changes. No process is needed. |

One consequence of the scope decision: Overlord's first-step composer (`MissionComposer`, `ObjectiveComposerPanel`, `MissionNewObjectiveBar`) keeps Overlord's own shell, field and recording bar. It and the chat composer start out looking the same and can drift apart, because nothing ties them together any more.

## What the code check changed

1. **Overlord needs a kit refresh before it can adopt ChatKit.** Six commits to `apps/LatchMobile/Sources` separate Overlord's vendored kit from `main`: about 1,450 added lines covering queue, withdraw, steer, `ConversationComposerLayout` and wire contract changes. The specification noted three differing files; the gap is ten files plus the generated contract.
2. **Half of the presentation layer is already free of Hub types.** Of the eleven files in `Sources/LatchMobileKit/ConversationPresentation/`, five reference no Hub type and can move to ChatCore unchanged: `ConversationComposerLayout`, `ConversationEnvelope`, `ConversationMarkdown`, `ConversationTailFollowState` and `ConversationToolCatalog` (1,264 lines, each with existing tests).
3. **The seam already exists in Latch.** `ConversationScreenContent` and `ConversationScreenActions` (`ConversationScreen.swift:9-62`) are a values-and-closures boundary between the store and the views. ChatKit's snapshot and intents are a cleaned version of these two types, not a new design.
4. **Hub types leak into views in five named places.** These are what the adapter must absorb:
   - `ConversationActivityNode.item` exposes a raw `ConversationItem`, and `ConversationTranscript.swift:241` switches on `node.item.kind`.
   - `ConversationRequestCard.swift` uses `ConversationJSONValue` 40 times, including a form schema parser at lines 520-600 that belongs in the adapter.
   - `AdvertisedCommand`, `ConversationAttachment` and `ConversationQueuedMessage` are passed to views directly.
   - `MessageStatus` and `ConversationOperationStatus` sit inside `ConversationMessagePresentation`.
   - Views take `ComposerDictationPhase` from `LatchDictation`. Overlord's composer imports `DictationKit` directly.
5. **Overlord already uses Latch's projection.** `ObjectiveConversationModel` calls `ConversationProjection.project`, `ConversationViewState.derive` and `ConversationComposerPresentation.derive`. Only its views are private copies (`ObjectiveConversationView.swift:370-742`). The duplication is in drawing, not in data.
6. **Colors are nearly neutral already.** Latch's chat views use semantic styles (`.secondary` 43 times, `.tint`, `Color.primary`) and four literal colors. The theme can be small.
7. **Platform floor.** Latch targets iOS 17.0 and Overlord 18.6. Both gate the glass effect on iOS 26. ChatKit targets iOS 17 with the same gate, and Swift tools 5.9 to match the kit.
8. **Overlord has no build CI**, only `contract-check.yml`, and it references DictationKit by local path rather than a pin. Parity checks on the Overlord side run locally until that changes.

## Target layout

```text
ChatKit (new repository)                 Latch (apps/LatchMobile)
├─ ChatCore   Foundation only            ├─ LatchMobileKit       no new dependency
├─ ChatUI     ChatCore + SwiftUI/UIKit   ├─ LatchChatAdapter     LatchMobileKit + ChatCore (new target)
├─ ChatFixtures  synthetic snapshots     └─ App                  ChatUI + LatchChatAdapter
└─ Gallery app target for previews
                                         Overlord Mobile
                                         └─ App                  ChatUI + LatchChatAdapter (from Vendor/LatchMobile)
```

Three rules keep the promise that a UI release never needs a new Latch archive:

- `LatchChatAdapter` is its own target. `LatchMobileKit` and `LatchNotificationKit` gain no dependency, so the notification extension and watch targets are untouched.
- The adapter declares ChatCore as `from: "1.0.0"` (up to the next major). Each app pins one exact ChatKit tag. SwiftPM resolves a single copy because both name the same URL.
- Within a major version ChatCore only adds. A ChatUI-only change is a minor or patch release. A breaking ChatCore change is a major release and is the one case that needs a new kit archive.

For day-to-day work, each app overrides the pin with a local ChatKit checkout in Xcode. Committed manifests always name a tag.

## Phases

The work runs in two steps. Step one (phases 0 to 5) gets everything working in Latch and touches no Overlord code. Step two (phases 6 and 7) retrofits Overlord Mobile. Each phase ends in a state that builds and ships, and Latch can release on ChatKit before Overlord starts.

### Phase 0. Prerequisites and baseline

- Write one set of synthetic conversations as JSON and load it in Latch's `ConversationPreviewFixtures`. Capture screenshots of Latch as the "before" record.
- Create the public `cooperativ-labs/ChatKit` repository with the MIT license.

Done when Latch renders the fixture file and the repository exists.

### Phase 1. ChatKit repository and ChatCore

- Scaffold `Package.swift` (tools 5.9, iOS 17, macOS 14), products `ChatCore` and `ChatUI`, and CI running `swift test` plus an iOS simulator build.
- Move the five Hub-free files and their tests from `LatchMobileKit` into ChatCore, renamed with a `Chat` prefix.
- Define the ChatCore display values: turn, entry, message, tool, activity group, request with typed form fields, notice, waiting row, attachment preview, recording state, paging, and the three-state control (absent, disabled with a reason, enabled). Define the intent enum.
- In `LatchMobileKit`, keep `ConversationProjection`, `ConversationViewState`, `ConversationInputPresentation`, `ConversationSessionFacts` and `ConversationComposerChrome`. They read Hub state and stay.
- Tag `0.1.0`.

Done when `swift test` passes on macOS with no Latch, Overlord or DictationKit checkout present.

### Phase 2. LatchChatAdapter

- Add the `LatchChatAdapter` target to `apps/LatchMobile/Package.swift` and `Tools/Distribution/Package.swift`, with the ChatKit dependency.
- Map the projection output to ChatCore values: flatten `ConversationActivityNode.item` into display fields, move the form schema parser out of `ConversationRequestCard.swift`, and convert typed answers back to `ConversationJSONValue`.
- Build one `ChatSnapshot` from a `ConversationStore`, replacing `ConversationScreenContent.init(store:)`. Map intents to store calls, replacing `ConversationScreenActions`.
- Add `LatchChatAdapter` to the module list in `scripts/package-latch-mobile-kit.sh` (line 34) so `Sources.sha256` covers it.
- Port the affected tests (`ConversationProjectionTests`, `ConversationInputTests`, `RichConversationContractTests`) to assert on adapter output.

Done when the adapter turns every existing fixture into a snapshot with stable identifiers and no Hub type in its public output.

What happened to the five originals copied into ChatCore in phase 1:

| File in `ConversationPresentation/` | Outcome |
| --- | --- |
| `ConversationMarkdown`, `ConversationTailFollowState`, `ConversationComposerLayout` | Deleted with their tests. No kit code used them. Latch's views use ChatCore's versions, so the app already links `ChatCore` at an exact tag. |
| `ConversationEnvelope` | Stays. `ConversationMessagePresentation` parses into it. |
| `ConversationToolCatalog` | Stays. `ConversationActivityGroup.summary` and `ConversationToolPresentation.descriptor` read it. |

The two that stay also fed Latch's views, which phase 3 has moved. Nothing outside the projection's own types reads either one now, so both can go along with the `envelope`, `summary` and `descriptor` properties. The copy of the form parser and request labels in `ConversationRequestCard.swift` went with the file in phase 4.

Since `1.0.0` the adapter accepts any ChatCore `1.x` (`from: "1.0.0"`, in both `Package.swift` files), so a new ChatKit tag changes only each app's exact pin.

### Phase 3. ChatUI reading

Phases 3 and 4 were built together on 12 December 2026 and released as ChatKit `0.3.0`. The gallery target and the phase 0 screenshot comparison were left for the final testing objective, and nothing has been run in a simulator yet.

- Move `ConversationTranscript`, `ConversationMessageRow`, `ConversationActivityDisclosure`, `ConversationMarkdownView` and `ConversationNotices` into ChatUI, reading ChatCore values. This is about 1,100 lines.
- Add `.chatColors(_:)` and an optional ChatUI typography modifier. Let hosts supply registered faces by role (body, heading and monospace) and weight, with system fonts for omitted or unavailable faces. ChatUI owns semantic text styles, sizes and Dynamic Type scaling. Use the same settings for SwiftUI and the UIKit selectable Markdown bridge, including inline and block code. Add the optional opening context row for Overlord's objective instruction.
- Add the gallery target rendering every fixture, used for previews and screenshots.
- Switch Latch's `ChatView` to `ChatTranscript` and delete the moved app files.

Done when Latch's transcript is drawn by ChatKit with no visible change against the phase 0 screenshots, including tail following, prepend position and Jump to latest.

### Phase 4. ChatUI requests

- Move `ConversationRequestCard` and its footer controls (615 lines) into ChatUI. Answers are held by request identifier and reset when the conversation identity changes.
- Implement draft preservation: the footer swaps composer for answer controls, and the draft returns untouched when the request clears, whether it settled here or elsewhere.
- Show the app-supplied fallback when a form cannot be expressed. Apply the shared typography settings to request text and form controls.

Done when the specification's request scenarios pass as ChatKit tests: answered elsewhere, consecutive requests, failed answer, unsupported form.

### Phase 5. ChatUI writing

Built on 12 December 2026 and released as ChatKit `1.0.0`. The file pickers are in `App/LatchMobile/Support/AttachmentPickers.swift` and dictation is mapped in `ConversationScreen`. `FloatingControl` is public in ChatUI because Latch's other screens use it. Nothing has been run in a simulator yet.

- Move `ConversationComposer`, `ComposerGlass`, `FloatingControl`, `ConversationAttachmentViews` and the recording views from `ConversationDictationViews` into ChatUI. This is about 1,300 lines.
- Replace `ComposerDictationPhase` with ChatCore's recording state. Latch maps it from `LatchDictation`, so ChatKit builds with `LATCH_DICTATIONKIT=0`.
- Keep file pickers, uploads and speech in the app. ChatUI emits pick, remove and recording intents.
- Choose one text field. Overlord's `ComposerTextView` accepts pasted attachments and Latch's field does not show that path, so the shared field must keep it. Apply the shared typography settings to the composer, including the editable UIKit field and its placeholder.
- Expose `ChatConversation` for the whole body, with `ChatTranscript` and `ChatComposer` public for the app wrappers.
- Tag `1.0.0` and build a new kit archive against it.

Done when Latch's chat is entirely ChatKit, `App/LatchMobile/Conversation/` holds only the wrapper and previews, and Latch's public CI passes.

### Phase 6. Overlord retrofit

- Take the phase 5 kit archive: update `ARCHIVE_SHA256` in Overlord's `scripts/fetch-latch-mobile-kit.sh` and fix the compile breaks in `Overlord/Lib/Latch/`. This one refresh closes the whole gap to Latch `main` and brings the adapter.
- Add ChatKit at the `1.0.0` tag to `Overlord.xcodeproj`.
- Replace the phone-side queue (`ObjectiveConversationModel.swift:445-502`) with `store.waitingMessages`.
- Load the shared fixture file in `LiveChatPreviewThread`.
- Rebuild `ObjectiveConversationView` as a wrapper around `ChatConversation` for objective and freeform chats. Keep host selection, binding freshness, supersession, access loss and the mission-question panel in the wrapper.
- Map Overlord's colors into the theme and DictationKit's phases into the recording state. Supply the existing `AppFont` faces to ChatUI in the wrapper for both objective and freeform chats.
- Delete the private rows (`ObjectiveConversationView.swift:370-742`) and `LiveChatComposerBar` once the fixtures match. Keep `ComposerMetrics`, `ComposerGlassContainer`, `ComposerRecordBar` and `ComposerTextView`: the first-step composer still uses them.
- Surface Steer, slash commands and structured form answers, which Overlord does not have today.
- Keep `LiveChatRecoveryLedger` as it is. ChatKit stores nothing.

Done when the same fixture uses the shared components and interactions across Latch, Overlord objective chat and Overlord freeform chat. Latch uses system fonts and both Overlord surfaces use the app's typography.

### Phase 7. Parity and upkeep

- Add a script in each app that renders the shared fixtures in the simulator and saves screenshots for phone and split iPad, light and dark, and the largest text size. Compare shared layout and controls with matching theme settings. Also verify the shipping configurations use the intended fonts and remain readable at large text sizes, including selectable Markdown, inline and block code, request forms and the editable composer.
- Document the release procedure in ChatKit's README: how to tag, how each app bumps its pin, how to roll back.
- Run the specification's acceptance checks once in full, including the single-app installs.

## Objectives

These were added to mission coo:1497 on 12 December 2026. They run in order. Each one tests as little as it can (compile, plus unit tests for moved code), and the last one tests the whole system.

| Objective | Work | Model | Effort | Repository |
| --- | --- | --- | --- | --- |
| coo:1497.hqmq | Copy the Hub-free presentation code into ChatCore, add the shared fixture file, tag 0.1.0 | Sonnet 5.5 | Medium | Latch, ChatKit |
| coo:1497.5jr4 | Define ChatCore's display values and intents | Opus 5.5 | High | ChatKit |
| coo:1497.pczy | Add LatchChatAdapter to the Latch kit and its archive | Opus 5.5 | Medium | Latch |
| coo:1497.7bsj | Move Latch's transcript and requests into ChatUI | Opus 5.5 | High | Latch, ChatKit |
| coo:1497.f3g6 | Move Latch's composer into ChatUI and release 1.0.0 | Opus 5.5 | Medium | Latch, ChatKit |
| coo:1497.bmc0 | Retrofit Overlord Mobile's chats onto ChatKit | Opus 5.5 | High | Overlord Mobile |
| coo:1497.x2cd | Test ChatKit thoroughly in both apps, add parity scripts and the release procedure | Opus 5.5 | High | All three |

The first objective copies the five Hub-free files instead of moving them. Kit code still uses the originals, and the kit must not depend on ChatKit. The adapter objective removes the ones nothing in the kit needs.

## Risks

- **ChatCore is frozen before Overlord has used it.** Step one tags `1.0.0` with Latch as the only consumer. If the retrofit shows the snapshot is missing something Overlord needs, adding it is a minor release. Changing an existing value is a major release and a new kit archive.
- **The retrofit is one large Overlord change.** The kit refresh, the queue move and the new interface land together in phase 6, because the phase 5 archive already includes the adapter.
- **Scroll behavior is the easiest thing to regress.** Tail following depends on stable row identity during streaming. Moving the views while changing their input types puts that at risk, so phase 3 changes types only and leaves layout alone.

## Out of scope

No change to the Conversation Hub, pairing, transport, terminal, backend or wire contract. No change to Overlord's mission creation, new-chat compose step or objective feed. No Mac or web renderer. No quick-reply feature. No change to how either app integrates DictationKit.
