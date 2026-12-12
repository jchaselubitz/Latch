import LatchMobileKit
import SwiftUI
import UIKit

/// What the composer's "+" menu can do to the session itself. Each action is
/// nil when this phone cannot offer it, and the menu leaves it out rather
/// than showing something that would only fail.
struct ConversationSessionActions {
    var takeTerminal: (() -> Void)?
    /// The `latch://` link that reopens this session from another app.
    var sessionLink: URL?
    /// Asks to stop; the caller confirms before anything is sent.
    var stop: (() -> Void)?
    var isStopping = false
    /// Opens this session's Git repository without attaching to anything.
    var openRepository: (() -> Void)?

    var isEmpty: Bool { takeTerminal == nil && sessionLink == nil && stop == nil && openRepository == nil }
}

/// The ordinary composer, and the one thing the chat screen is built around.
///
/// One glass shell in two rows: the text field on top, growing upward as it
/// fills, and a footer row of buttons below it,
/// `[+] … [mic] [send/queue] [stop]`. Staged files sit inside the shell above
/// the field; command suggestions and the quiet notices sit above the shell.
///
/// The field stays editable whatever the host says, including while offline.
/// While the host cannot take a message the send button queues it instead,
/// and the reason reads as a quiet line above the shell, not an error. A
/// running turn has no such line: the buttons alone show it. Which buttons
/// show is `ConversationComposerLayout`'s decision.
struct ConversationComposer: View {
    @Binding var draft: String
    @FocusState.Binding var focused: Bool
    let presentation: ConversationComposerPresentation
    var placeholder = "Message"
    var sessionActions = ConversationSessionActions()
    var attachments = ConversationAttachmentControls()
    var commands: [AdvertisedCommand] = []
    var canUseSlashCommands = false
    /// Stops the running turn; nil when there is nothing to stop. While set,
    /// the stop button takes the send button's place, and the send button
    /// returns to its left once there is something to send.
    var stopTurn: (() -> Void)?
    var stopStatus: String?
    /// The mic slot. Nil (a build without dictation) shows no mic.
    var dictation: ConversationDictationControls?
    var steer: (() -> Void)?
    let send: (String) -> Void

    /// The picker the "+" menu asked for, presented by the modifier below.
    @State private var attachmentSource: ConversationAttachmentSource?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ComposerGlassGroup {
            VStack(alignment: .leading, spacing: 6) {
                if !commandPicker.commands.isEmpty {
                    commandSuggestions
                }
                notices
                shell
            }
        }
        .padding(.horizontal, ComposerMetrics.horizontalMargin)
        .padding(.top, 8)
        .padding(.bottom, 8)
        .conversationAttachmentPickers(source: $attachmentSource, add: attachments.add)
    }

    private var layout: ConversationComposerLayout {
        ConversationComposerLayout(
            draft: draft,
            presentation: presentation,
            stagedFileCount: attachments.items.count,
            isUploading: attachments.isUploading,
            canUseSlashCommands: canUseSlashCommands,
            canStop: stopTurn != nil,
            canSteer: steer != nil,
            dictation: dictation?.layoutState ?? .notOffered
        )
    }

    private var commandPicker: ConversationCommandPickerPresentation {
        .init(draft: draft, catalog: commands, canSelect: canUseSlashCommands)
    }

    /// Quiet lines above the shell, inset to line up with the field's text.
    @ViewBuilder
    private var notices: some View {
        Group {
            if layout.blocksSlashCommand {
                ConversationSendNoticeView(notice: .init(
                    kind: .agentState, title: "Slash commands need an idle turn", detail: nil
                ))
            }
            if let notice = presentation.notice {
                ConversationSendNoticeView(notice: notice)
            }
            if let status = stopStatus {
                Text(status)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            // Dictation is local, so its lines are about this phone, never
            // the Mac: a failure (a tap on the mic retries), or the fallback
            // to Apple's recognizer when the shared model is missing.
            if let failure = dictation?.failure {
                ConversationSendNoticeView(
                    notice: .init(kind: .unavailable, title: failure, detail: nil),
                    symbol: "mic.slash",
                    identifier: "conversation.composer.dictationNotice"
                )
            } else if let notice = dictation?.notice {
                ConversationSendNoticeView(
                    notice: .init(kind: .agentState, title: notice, detail: nil),
                    symbol: "waveform",
                    identifier: "conversation.composer.dictationNotice"
                )
            }
        }
        .padding(.horizontal, ComposerMetrics.contentInset + Self.fieldTextInset)
    }

    /// How far the field's text sits inside the content inset; the notices
    /// above the shell line up with it.
    private static let fieldTextInset: CGFloat = 4

    /// The glass container: staged files, the field, then the footer.
    private var shell: some View {
        VStack(alignment: .leading, spacing: ComposerMetrics.rowSpacing) {
            if !attachments.items.isEmpty || attachments.phase != .idle {
                ConversationAttachmentStrip(controls: attachments)
            }
            field
            footer
        }
        .padding(ComposerMetrics.contentInset)
        .frame(maxWidth: .infinity, alignment: .leading)
        .composerGlassShell()
    }

    /// A bounded list in the input inset keeps suggestions above the keyboard
    /// and reserves transcript space for them. The field remains mounted.
    private var commandSuggestions: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(Array(commandPicker.commands.enumerated()), id: \.offset) { _, command in
                    Button {
                        guard let text = commandPicker.inserting(command) else { return }
                        draft = text
                        focused = true
                    } label: {
                        VStack(alignment: .leading, spacing: 3) {
                            Text("/" + command.name).font(.body.weight(.medium))
                            if !command.description.isEmpty {
                                Text(command.description).font(.caption).foregroundStyle(.secondary)
                            }
                            if let source = command.source, !source.isEmpty {
                                Text(source).font(.caption2).foregroundStyle(.secondary)
                            }
                        }
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .padding(.horizontal, ComposerMetrics.contentInset + 4)
                        .padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!commandPicker.canSelect)
                    .accessibilityElement(children: .combine)
                    .accessibilityHint(commandPicker.canSelect
                        ? "Inserts this command into your draft."
                        : "Slash commands need an idle turn.")
                    .accessibilityIdentifier("conversation.composer.command." + command.name)
                }
            }
            .padding(.vertical, 6)
        }
        .frame(maxHeight: 220)
        .composerGlassShell(cornerRadius: 20)
        .accessibilityIdentifier("conversation.composer.commands")
    }

    /// The top row. It has no fill of its own: the shell is its background.
    /// One line at rest, growing upward as text is typed.
    private var field: some View {
        TextField(
            text: $draft,
            prompt: Text(placeholder).foregroundStyle(.secondary),
            axis: .vertical
        ) {
            Text(placeholder)
        }
        .lineLimit(ComposerMetrics.fieldLineLimit)
        .textFieldStyle(.plain)
        .focused($focused)
        .padding(.horizontal, Self.fieldTextInset)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .leading)
        // The whole row is the target: a tap anywhere in it raises the
        // keyboard. Simultaneous, so cursor placement and selection inside
        // the text still work.
        .contentShape(Rectangle())
        .simultaneousGesture(TapGesture().onEnded { focused = true })
        .accessibilityIdentifier("conversation.composer.field")
    }

    /// The bottom row: `[+] … [mic] [send/queue] [stop]`, or the record bar
    /// in its place while dictation listens. It reaches out by the buttons'
    /// hit slop so their circles, not their 44pt targets, line up with the
    /// content inset.
    private var footer: some View {
        let layout = layout
        return ComposerFooterSlot(
            isRecording: layout.showsRecordBar,
            level: dictation?.level ?? 0,
            stopRecording: { dictation?.stop() }
        ) {
            HStack(spacing: 0) {
                moreMenu
                Spacer(minLength: 0)
                if layout.showsMic, let dictation {
                    ComposerMicButton(
                        controls: dictation,
                        isBusy: layout.micIsBusy,
                        isUnavailable: layout.micIsUnavailable
                    )
                    .composerMicAnchor()
                }
                if layout.canSteer, let steer {
                    Button(action: steer) {
                        Text("Steer")
                            .font(.subheadline.weight(.semibold))
                            .padding(.horizontal, 12)
                            .frame(minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(Color.accentColor)
                    .accessibilityHint("Sends this message into the current turn.")
                    .accessibilityIdentifier("conversation.composer.steer")
                }
                if layout.showsSend {
                    sendButton(layout)
                }
                if let stopTurn, layout.showsStop {
                    stopButton(stopTurn)
                }
            }
        }
        .padding(-ComposerMetrics.hitSlop)
    }

    private var moreMenu: some View {
        Menu {
            // Attachments lead: they are about the message being written.
            // A Mac without the route, or a phone without the composer's
            // grant, gets no attachment items at all rather than dead ones.
            if attachments.isAvailable {
                Section {
                    Button { attachmentSource = .photoLibrary } label: {
                        Label("Photo library", systemImage: "photo.on.rectangle")
                    }
                    if ConversationAttachmentSource.cameraAvailable {
                        Button { attachmentSource = .camera } label: {
                            Label("Take photo", systemImage: "camera")
                        }
                    }
                    Button { attachmentSource = .file } label: {
                        Label("File", systemImage: "doc")
                    }
                }
                .disabled(attachments.isUploading)
            }
            if let takeTerminal = sessionActions.takeTerminal {
                Button(action: takeTerminal) {
                    Label("Take terminal", systemImage: "terminal")
                }
                .accessibilityHint("Opens the live terminal here and detaches it from your Mac.")
            }
            if let openRepository = sessionActions.openRepository {
                Button(action: openRepository) {
                    Label("Open repository", systemImage: "arrow.triangle.branch")
                }
                .accessibilityHint("Shows this folder's Git repository. It does not attach.")
            }
            if let link = sessionActions.sessionLink {
                Button {
                    UIPasteboard.general.url = link
                } label: {
                    Label("Copy session link", systemImage: "link")
                }
                .accessibilityHint("Copies a latch:// link that opens this session.")
            }
            if let stop = sessionActions.stop {
                Divider()
                Button(role: .destructive, action: stop) {
                    Label(sessionActions.isStopping ? "Stopping…" : "Stop session", systemImage: "stop.circle")
                }
                .disabled(sessionActions.isStopping)
            }
        } label: {
            Image(systemName: "plus")
        }
        .menuStyle(.button)
        .buttonStyle(ComposerFooterButtonStyle())
        // A menu label otherwise takes the accent colour.
        .tint(.primary)
        .disabled(sessionActions.isEmpty && !attachments.isAvailable)
        .accessibilityLabel("More")
        .accessibilityIdentifier("conversation.composer.more")
    }

    private func sendButton(_ layout: ConversationComposerLayout) -> some View {
        Button {
            let text = draft
            draft = ""
            send(text)
        } label: {
            if attachments.isUploading {
                ProgressView()
            } else {
                Image(systemName: layout.sendSymbol)
            }
        }
        // Accent-filled only when a send would go through; otherwise the
        // subtle fill with a quiet glyph.
        .buttonStyle(ComposerFooterButtonStyle(prominent: layout.canSubmit))
        .disabled(!layout.canSubmit)
        .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: layout.canSubmit)
        .accessibilityLabel(layout.sendAccessibilityLabel(isUploading: attachments.isUploading))
        .accessibilityHint(presentation.notice?.title ?? "")
        .accessibilityIdentifier("conversation.composer.send")
    }

    private func stopButton(_ stop: @escaping () -> Void) -> some View {
        Button(action: stop) {
            Image(systemName: "stop.fill")
        }
        .buttonStyle(ComposerFooterButtonStyle())
        .accessibilityLabel("Stop current turn")
        .accessibilityIdentifier("conversation.stopTurn")
    }
}

/// Why sending is off, as one small line. Agent states are quiet and
/// informational; only a lost connection or an unavailable host uses a
/// warning symbol.
struct ConversationSendNoticeView: View {
    let notice: ConversationSendNotice
    /// Overrides the kind's symbol, for lines that are not about sending.
    var symbol: String?
    var identifier = "conversation.composer.notice"
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 5) {
            Image(systemName: symbol ?? kindSymbol)
            Group {
                if let detail = notice.detail {
                    Text(notice.title).fontWeight(.medium) + Text(" · ") + Text(detail)
                } else {
                    Text(notice.title).fontWeight(.medium)
                }
            }
            // More room at accessibility sizes, where two lines hold a few words.
            .lineLimit(dynamicTypeSize.isAccessibilitySize ? 5 : 2)
            Spacer(minLength: 0)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier(identifier)
    }

    private var kindSymbol: String {
        switch notice.kind {
        case .agentState: "hourglass"
        case .connection: "wifi.slash"
        case .unavailable: "nosign"
        }
    }
}
