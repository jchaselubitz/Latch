# Latch Mobile composer redesign

Mission coo:1473. Goal: Latch Mobile's chat composer becomes one Liquid
Glass container with two rows: the text field above a footer row of buttons,
modelled on Overlord Mobile's MissionComposer panel. Attachments, the send queue and
Stop keep working as they do now. Dictation (mission coo:1472) gets a fixed
place in the new layout.

## Reference designs (OverlordMobile)

| Piece | File | Take | Leave |
| --- | --- | --- | --- |
| iPad "New chat" bar (the attached screenshot) | `Overlord/Views/Compose/IPadChatBar.swift` | `+` in a 36pt circle with a subtle fill (`foreground.opacity(0.06)`, `0.10` in dark mode), a muted one-line label, a trailing mic glyph, a glass capsule about 52pt high, and a soft shadow | The agent/model chip, the live-activity dot, and the circle-only fallback |
| Expanding composer | `Overlord/Views/Compose/MissionComposer.swift` | **One** rounded container with a 28pt corner radius. Collapsed, it is one row tall and reads as a capsule. Expanded, the same radius reads as a panel. Only the height animates (expand `.spring(response: 0.42, dampingFraction: 0.86)`, collapse `.spring(response: 0.34, dampingFraction: 0.92)`, with `easeOut` under Reduce Motion). The content cross-fades with an opacity-only transition, because a move or scale squashes the controls. The panel has a grabber, attachments, a 2–8 line field, notices, and a bottom action row (attach, spacer, mic, primary) | The project, resource, due-date and agent triggers and their selector drawers. Also the mission/chat mode toggle, the pairing card, and Run/Create |
| Glass shell | `OverlordCore/Compose/ComposerGlassContainer.swift` | `.glassEffect(.regular.interactive(), in: RoundedRectangle(cornerRadius:, style: .continuous))` with a 1pt `border.opacity(0.4)` hairline. Before iOS 26 it falls back to `.ultraThinMaterial` with a stroke and shadow. Content inset is 14pt | The perf-harness switches |
| Record bar | `Overlord/Views/Compose/ComposerRecordBar.swift` (`ComposerRecordBar`, `ComposerActionRow`) | While recording, the action row is swapped for a full-width capsule that stops the recording. It shows a level meter and an elapsed clock, and grows out of the mic's position | Overlord's `AppColors`/`AppFont`. Latch uses system styles |
| Mic | `Overlord/Views/Compose/DictationMicButton.swift` | Tap to toggle, or hold for push-to-talk (`MicPressInteraction`). While listening it shows a pulse | Supplied by coo:1472 |

## Latch today

- `apps/LatchMobile/App/LatchMobile/Conversation/ConversationComposer.swift`
  is laid out as `+` menu, field capsule, Send/Queue, and Stop. Each is its
  own floating glass control (`FloatingControl`, 48pt). Above the row it
  stacks the command suggestions, the slash-command notice,
  `ConversationSendNoticeView`, the stop status, and
  `ConversationAttachmentStrip`.
- `ConversationScreen.inputSurface` hosts the composer in a bottom
  `safeAreaInset` above a fade gradient, capped at
  `ConversationTranscript.maxColumnWidth`. A pending request replaces the
  composer, and the draft survives underneath. That path does not change.
- `Support/FloatingControl.swift` already branches on `#available(iOS 26, *)`
  to use `glassEffect(Glass.regular[.tint].interactive(), in:)`, with a
  `.regularMaterial` fallback. The deployment target is **iOS 17**, so every
  glass call needs this branch.
- Rules that must not change: what `canSubmit` allows, the queue glyph
  (`clock.arrow.circlepath`) when `!canSend && canQueue` with no files, the
  rule that files never queue, and the slash-command gate. Stop takes Send's
  place while the draft is empty, and Send comes back beside Stop once there
  is content. The `+` menu keeps its session actions (Take terminal, Open
  repository, Copy session link, Stop session).
- Accessibility identifiers used by tests and harnesses:
  `conversation.composer.field`, `.send`, `.more`, `.commands`,
  `.command.<name>`, `.notice`, and `conversation.stopTurn`.

## Target behaviour (revised 2026-12-09)

The user dropped the one-line collapsed pill. The composer now rests as a
**two-row** glass container. The same design applies to Latch Mobile's
`ConversationComposer` (this mission) and to Overlord Mobile's
`LiveChatComposerBar` (a separate mission in the Overlord project).

1. **One glass container, two rows by default.** The container is a
   continuous rounded rectangle with a 28pt corner radius, like
   `MissionComposer`'s expanded panel.
   - The top row is the text field: a muted placeholder, 1 line at rest,
     growing to 6–8 lines as text is typed.
   - The bottom row is the footer: `[+] … [mic?] [send/queue] [stop?]`.
   - Staged files appear above the field, inside the container.
   - The container has no grabber, no collapse, and no project, resource or
     agent/model selectors.
2. **Footer buttons** take the iPad "New chat" bar's look: a 36pt `+` circle
   with a subtle fill, a plain mic glyph, and a filled primary button that is
   accented only when a send would go through. Inner buttons use subtle fills,
   not nested glass.
3. **Behaviour is unchanged.** Send, the queue, Stop (in place of Send while
   the draft is empty, beside it once there is content), files never queuing,
   the slash-command gate and the `+` menu's session actions all stay as they
   are. Tapping anywhere on the field row focuses the field.
4. Notices (send notice, slash-command notice, stop status) and command
   suggestions sit above the glass shell.
5. **Glass.** On iOS 26 use SwiftUI's Liquid Glass API: `glassEffect(.regular.interactive(), in:)`
   on the shell, inside a `GlassEffectContainer` that also holds any glass
   siblings, such as the command list. Before iOS 26, use the
   `FloatingControlBackground`-style material fallback.
6. **Dictation slot.** The composer takes an optional
   `ConversationDictationControls`. When it is nil, no mic is shown. Mission
   coo:1472 supplies it. While dictation is listening, a record bar replaces
   the footer row (Overlord's `ComposerActionRow` pattern).

## Objectives

1. coo:1473.57jr, composer state and glass shell: a pure layout/controls model
   in `LatchMobileKit` with tests, plus the rebuilt two-row
   `ConversationComposer` with the dictation seam.
2. coo:1473.gptq, dictation in the new composer: the mic control, the record
   bar takeover, and wiring to coo:1472's `DictationService`. This depends on
   coo:1472 delivering the service into the Latch app target.
3. Overlord mission coo:1475 (objective coo:1475.cafx): the same two-row glass design for Overlord
   Mobile's `LiveChatComposerBar`.
