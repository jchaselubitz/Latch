# One chat interface for Latch and Overlord Mobile

Implementation plan for coo:1497 · Product decisions approved 12 December 2026 · Implementation pending

## Approved product decisions

1. **One visual and interaction design.** For the same content, capabilities, screen size and accessibility settings, both apps share components, spacing, semantic text styles, gestures and transitions. Hosts can choose colors, font faces and surrounding navigation. Latch uses system fonts and Overlord Mobile uses its bundled fonts.
2. **A dedicated ChatKit repository from day one.** Publish a standalone Swift package with its own tests, versions and releases. Each app bundles ChatKit and works independently. A UI release must never require a new Latch transport archive.
3. **ChatKit serves three Latch-backed experiences.** Use the full conversation interface for Latch sessions, Overlord Mobile objective chats and Overlord Mobile freeform chats. Mission creation and the objective feed reuse individual components and retain their own workflows.
4. **Pending agent requests replace the composer.** Use Latch’s footer behavior across apps. Preserve the draft, keep a marker in history and restore the composer when the request clears. Overlord mission questions stay in the mission panel.

## Where the interface ends

The dividing line is simple. **ChatKit decides how to show a conversation and how a gesture feels. The host app decides which conversation this is and what a gesture can do.** Latch still owns the Conversation Hub, device pairing, connections, session state, terminal and protocol. Overlord still determines which session belongs to an objective and whether the user can act on it.

For example, when a working agent can accept queued text, both apps should show the same Queue button, waiting row and edit affordance. Tapping Queue invokes the current app's queue operation. Only that app knows where the text waits, whether it can still be sent and when to flush it. A UI update can never flush a queue.

## What already matches and where it has drifted

Latch app paths in the table start at `apps/LatchMobile/App/LatchMobile/`. Overlord Mobile paths start at its repository root.

| Area | Latch | Overlord Mobile | Shared behavior |
| --- | --- | --- | --- |
| Data | `ChatView.swift` owns the store lifecycle. `Conversation/ConversationScreen.swift` builds content and actions, excluding waiting items from the transcript. | `Overlord/Lib/Latch/ObjectiveConversationModel.swift` projects store items for objective and freeform sessions. Its draft also has a local queue. | Keep one `ConversationProjection` in LatchMobileKit. Render each waiting item exactly once, above the field. Reconcile by identity, never by matching text. |
| Reading | `ConversationTranscript` uses `ConversationTailFollowState`, stable row IDs, older and newer windows and a 760-point column. | `Overlord/Views/Compose/ObjectiveConversationView.swift` scrolls to the bottom on last-item changes unless prepending. It has its own private row views. | Adopt Latch's reading behavior. Follow the tail until the reader scrolls away, preserve position across prepends, and offer Jump to latest. Keep the selected text and expanded activity stable during streaming. |
| Agent requests | `ConversationRequestCard` marks the active request in history. `ConversationRequestControls` replaces the composer and supports structured fields. | The private request card offers answers inline through the objective model. Overlord blocking questions open the mission separately. | Use one active answer area in the footer and a marker in history. Restore the untouched draft afterward. Keep settled outcomes in the thread. |
| Writing | `Support/ComposerGlass.swift` and `ConversationComposerLayout` govern the two-row field, mic, Send, Queue and Stop. | `OverlordCore/Compose/ComposerMetrics.swift` explicitly calls out its Latch twin. `LiveChatComposerBar` combines layout, model calls, pickers and dictation. | One glass shell, field, footer, recording bar and attachment strip. Preserve the 28-point radius, 14-point inset, 12-point margin, 8-point gap and 44-point hit targets. |

Use Latch's richer transcript and request behavior as the initial reference. This intentionally changes Overlord's auto-scroll and inline answering. Validate both changes together on long threads before rollout. Keep Overlord's objective instruction as a leading context row, absent in freeform chats. It has no Hub item ID and must never be sent or counted as a turn.

## Ownership and dependencies

```text
Latch ChatView + Overlord ObjectiveConversationView
    → LatchChatAdapter → LatchMobileKit + ChatCore
    → ChatUI → ChatCore
```

* **ChatCore** contains Foundation values for display, stable IDs, supported actions, text formatting and pure interaction rules. Move tail following, Markdown parsing and composer layout decisions here after separating their inputs from Hub types. Keep grouping by parent and ordinal, connector interpretation, request eligibility and operation reconciliation in LatchMobileKit.
* **ChatUI** depends only on ChatCore and Apple frameworks. It owns SwiftUI views, the iOS selectable text bridge, keyboard and safe-area behavior, accessibility, animations, spacing, type sizes, Dynamic Type scaling, system font defaults and default colors. Share the Markdown behavior that drops remote images, renders raw HTML literally and opens allowed links only on a tap. Hosts can supply semantic colors and registered font faces for body, headings and monospace text. ChatUI applies those settings to SwiftUI and UIKit text, falling back to system fonts for omitted or unavailable faces. Hosts own font assets and registration. ChatKit owns row layout and button order.
* **LatchChatAdapter** lives with LatchMobileKit and depends on it and ChatCore. Map the existing projected turns, request details, notices and grouped item anchors once for both apps. Keep raw `ConversationActivityNode.item.kind`, `ConversationJSONValue`, wire commands and store references out of ChatKit. Convert typed field answers back to the supported Hub shapes here. Do not copy the wire schema or build a second projector.
* **App wrappers** own observations, draft bindings, session identity, navigation, permissions, file pickers, uploads and speech services. Latch keeps terminal fallback, Take terminal, repository actions and session termination confirmation. Overlord keeps host selection, binding freshness, supersession, open-mission actions, guidance and access loss. A shared Stop button cancels a turn only. It never terminates a session or takes the terminal.

This extra mapping step buys an independently buildable UI. Putting the views directly in LatchMobileKit would couple previews and future consumers to a package whose manifest requires a native transport binary. Sharing only measurements would leave two implementations of scrolling, requests and composing.

## Proposed public surface

Expose `ChatConversation` for the whole body, plus the same `ChatTranscript` and `ChatComposer` used inside it. Keep individual row implementations internal. The following illustrates the call site, not a committed Swift API.

```swift
ChatConversation(
    snapshot: adapter.snapshot,
    draft: $draftText,
    onIntent: handleChatIntent
)
.id(conversationIdentity)
.chatColors(colors)
.chatTypography(typography)
```

| Input or output | Responsibility |
| --- | --- |
| Snapshot | Immutable turns and entries, optional opening context, phase, paging anchors, pending request, operation and queue rows, attachment previews, recording state and controls. Use stable IDs scoped to the conversation. Preserve unknown entries as readable placeholders. |
| Draft and transient state | Bind text to the app's draft. ChatKit owns focus, expansion, scroll position and temporary answers keyed by request ID. Reset these on identity changes. The app cancels recording and rejects late callbacks from a previous session. |
| Controls | Each action is absent, disabled with a reason, or enabled. The app supplies allowed submission mode, cancel, steer, attachment sources, commands, dictation and permitted recovery or answer actions. ChatKit chooses placement, labels and transitions. Missing capabilities produce no control or empty slot. |
| Intents | Emit explicit send or queue, cancel turn, steer, edit/remove waiting item, load older/newer, jump, pick/remove file, recording gesture and answer events with the relevant IDs. Return results through updated state. The app rechecks identity, authority and current mode before acting. A stale Send tap cannot silently become Queue. |

For a working turn with an empty draft, show Stop if available. With text, show the permitted primary action beside Stop. Files can be sent alone but cannot queue. Only offer slash commands when eligible. Recording replaces the footer and submission waits for transcription. When an agent request arrives, stop recording and route any final transcription to the original draft. Keep text and staged files bound to that conversation. Show one set of answer controls in the footer. While the request is pending, retain the draft even if answering fails. When the request settles locally or elsewhere, restore the draft without sending it. If another request takes its place, clear the previous answer fields and keep the draft hidden until the last request clears. If the adapter cannot express a required form, show the supplied fallback instead of submitting partial answers. Keep read-only history visible when allowed and remove content immediately on access loss.

Keep queue flushing, retries and unknown outcomes outside the view. Overlord's `LiveChatRecoveryLedger` retains scoped unresolved operation IDs while content stays in memory. Preserve that policy and Latch's own store policy. ChatKit writes no transcript, draft, attachment or recovery data to disk. A reconnect or view reappearance never resends an uncertain operation.

## Adoption by surface

* **Overlord's new-chat and mission creation flows** reuse the composer shell, text field, attachment strip and recording controls. `MissionComposer` keeps project and agent selectors, mission creation, Run and the mode switch. `IPadChatBar` remains a launcher. The objective feed in `MissionChatBackdrop` and `MissionChatBubble` uses shared message styling and text rendering while retaining work-item metadata, ordering and navigation. Expose a small reusable message container for this use.
* **A future quick reply** can mount just `ChatComposer` with text and Send. No dummy session, hidden transcript, attachment provider, agent picker or queue is needed. Leave that feature unbuilt. Start with iOS and iPadOS. Keep UIKit confined to platform views so a Mac renderer can follow. A web client would need its own renderer.

## Distribution and rollout

Follow DictationKit's single-source, linked-library model. Latch's `apps/LatchMobile/Dictation/Package.swift` pins a private revision with an opt-out. Overlord's Xcode project references `../DictationKit` locally. Keep those integrations in the apps. Chat is essential, so a clean Latch build must have the UI even with `LATCH_DICTATIONKIT=0`.

1. **Establish the baseline.** Capture matching synthetic conversations in Latch's `ConversationPreviewFixtures` in `ConversationPreviews.swift` and Overlord's `LiveChatPreviewThread`. Record intentional differences above. Compare the actual vendor pin before coding. The inspected Overlord `Vendor/LatchMobile` lacks `ConversationComposerLayout.swift` and differs in `ConversationInputPresentation.swift` and `ConversationSessionFacts.swift`. Do not assume sibling sources ship together.
2. **Create and release ChatKit independently.** Create the dedicated repository with a root `Package.swift`, ChatCore and ChatUI products, synthetic previews and tests. Target iOS 17, the lower app minimum. Keep ChatCore testable on macOS. Publish versioned SwiftPM tags accessible to clean builds, including Latch’s public CI. Keep speech services and private dependencies outside ChatKit. Prove a user message and streaming Markdown reply work in isolation.
3. **Connect both apps to the same release.** Each app pins the same tested ChatKit tag and links ChatUI directly. Add LatchChatAdapter to Latch’s `apps/LatchMobile/Package.swift` and `apps/LatchMobile/Tools/Distribution/Package.swift`. The adapter uses a compatible ChatCore version range from the same package URL so SwiftPM resolves one copy. Include the adapter sources in `scripts/package-latch-mobile-kit.sh` and verify checksum coverage. Refresh Overlord’s `scripts/fetch-latch-mobile-kit.sh` pin for the adapter introduction. Keep ChatKit sources out of that archive and ChatUI off notification, watch and transport targets.
4. **Migrate the three Latch-backed experiences.** Render the same fixture in Latch, Overlord objective chat and Overlord freeform chat. Move reading, activity and paging first, followed by requests and notices, then composing, queue and recording. Compare each step before deleting duplicate views. Keep session callbacks and product-specific navigation in the wrappers. Adopt the shared components in mission creation, new chat and the objective feed.
5. **Maintain parity across releases.** For a compatible UI update, change only consumer ChatKit pins and lockfiles. Run shared fixtures in both apps and record the resolved revision. Coordinate app releases for visual parity. Existing installations pick up changes with their own app updates. Roll back each consumer to its last tested package pin and compatible wrapper.

### Acceptance checks for implementation

- Build and preview ChatKit without Latch, Overlord, DictationKit, a host or the native framework. Run pure tests for grouped anchors, streaming edits, form identity, control combinations and missing capabilities.
- Upgrade ChatKit by one compatible UI release in both apps without rebuilding the Latch archive. Verify each clean build resolves one ChatKit revision without a sibling ChatKit checkout.
- Compare both hosts with identical fixtures, colors and typography on phone and split-screen iPad, light and dark, large Dynamic Type, VoiceOver and Reduce Motion. Verify keyboard clearance, scroll retention during new activity, jump to latest, code selection and long request forms.
- Compare spacing, control order and gestures across Latch sessions, Overlord objective chats and Overlord freeform chats. Verify Latch uses system fonts, Overlord uses its bundled Inter, Space Grotesk and IBM Plex Mono, and both configurations scale with Dynamic Type. Verify mission creation still supports Run and the feed still opens the correct objective.
- Start a draft with a staged file, receive an agent question, then settle it on another device. Verify one answer area, no inline duplicate, exact draft recovery and no send. Repeat with consecutive requests and a simultaneous Overlord mission question.
- Exercise text, file-only, busy queue, edit/remove, Stop, interrupted dictation, unsupported forms, answers settled elsewhere and unconfirmed sends. Assert one intent per tap, no automatic retry and no duplicate waiting row.
- With only Latch installed, test chat without taking the terminal and with dictation disabled. With only Overlord installed, test objective and freeform chats, an Overlord question alongside a Hub request, grant downgrade, session replacement, revocation and relaunch. Check that the right session receives each action and no chat content is persisted by the UI.

The first milestone is the same conversation rendered in both apps from one package with each app's existing services intact. No connection, Hub, terminal, backend or wire-contract change is proposed.
