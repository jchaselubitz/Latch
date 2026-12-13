import ChatCore
import Foundation
import LatchMobileKit

/// What the app adds to a conversation that its store does not know.
public struct LatchChatHost: Equatable, Sendable {
    /// The app a person would update, named where content is too new to show.
    public var appName: String
    public var placeholder: String
    /// What the conversation is about, when it began somewhere else.
    public var openingContext: ChatOpeningContext?
    /// Set when the conversation may only be read, with the reason. Every
    /// control that would change something is then left out, and
    /// `LatchChatAdapter.perform` refuses the intents behind them.
    public var readOnly: ChatNotice?
    /// Where files can be picked from. Empty when the Mac does not take files
    /// or this device may not send them.
    public var attachmentSources: [ChatAttachmentSource]
    public var acceptsPastedFiles: Bool
    public var recording: ChatRecordingState
    /// The app's own items in the "+" menu.
    public var menu: [ChatHostAction]

    public init(
        appName: String = "Latch",
        placeholder: String = "Message",
        openingContext: ChatOpeningContext? = nil,
        readOnly: ChatNotice? = nil,
        attachmentSources: [ChatAttachmentSource] = [],
        acceptsPastedFiles: Bool = false,
        recording: ChatRecordingState = ChatRecordingState(),
        menu: [ChatHostAction] = []
    ) {
        self.appName = appName
        self.placeholder = placeholder
        self.openingContext = openingContext
        self.readOnly = readOnly
        self.attachmentSources = attachmentSources
        self.acceptsPastedFiles = acceptsPastedFiles
        self.recording = recording
        self.menu = menu
    }
}

/// A `ConversationStore` as ChatKit sees it: one snapshot out, intents in.
///
/// It holds nothing of its own. Build one wherever it is needed; reading
/// `snapshot` in a view's body subscribes the view to the store.
@MainActor
public struct LatchChatAdapter {
    let store: ConversationStore
    let host: LatchChatHost

    public init(store: ConversationStore, host: LatchChatHost = LatchChatHost()) {
        self.store = store
        self.host = host
    }

    public var snapshot: ChatSnapshot {
        let viewState = viewState
        // A message still waiting is drawn with its controls above the
        // composer, not as something already said.
        let waiting = store.waitingMessages
        let waitingIDs = Set(waiting.map(\.id))
        let items = waitingIDs.isEmpty ? store.items : store.items.filter { !waitingIDs.contains($0.id) }
        let transcript = ConversationProjection.project(
            items: items,
            state: store.state,
            operations: store.operations,
            resolveAttempts: store.resolveAttempts
        )
        let mapping = ChatTranscriptMapping(
            appName: host.appName,
            answering: ChatAnswerAvailability(
                isReadOnly: isReadOnly, canResolve: store.canResolve, reason: store.resolveReason
            )
        )
        return ChatSnapshot(
            conversationID: store.sessionID,
            phase: ChatPhase(viewState),
            statusLine: viewState.statusLine(in: transcript, turnOutcome: store.turnOutcome),
            banners: banners,
            openingContext: host.openingContext,
            turns: transcript.turns.map(mapping.turn),
            paging: paging(tailID: items.last?.id),
            turnControls: turnControls,
            backgroundTaskCount: Int(store.state?.backgroundWork?.count ?? 0),
            sessionFacts: ConversationSessionFacts.line(store.state),
            operations: ConversationOperationPresentation.rows(for: store.operations).map(operation),
            waiting: waiting.map(waitingMessage),
            input: host.readOnly.map(ChatInput.readOnly) ?? .composer(composer)
        )
    }

    // MARK: - Facts the snapshot and the intents must agree on

    var isReadOnly: Bool { host.readOnly != nil }

    var viewState: ConversationViewState {
        .derive(
            socketState: store.socketState,
            connectionError: store.connectionError,
            state: store.state,
            hasItems: !store.items.isEmpty
        )
    }

    var submit: ChatSubmitControl { Self.submit(presentation) }

    var canUseCommands: Bool {
        ConversationComposerChrome.canUseSlashCommands(
            viewState: viewState, state: store.state, canSend: store.canSend && store.socketState == .open
        )
    }

    private var presentation: ConversationComposerPresentation {
        .derive(
            viewState: viewState,
            state: store.state,
            canSend: store.canSend,
            sendReason: store.sendReason,
            connectionError: store.connectionError
        )
    }

    private static func submit(_ presentation: ConversationComposerPresentation) -> ChatSubmitControl {
        if presentation.canSend {
            return ChatSubmitControl(mode: presentation.hostQueues ? .queueOnHost : .send)
        }
        if presentation.canQueue {
            return ChatSubmitControl(
                mode: .queueOnDevice,
                files: .disabled(reason: "Files can be sent once the agent is ready.")
            )
        }
        let off = ChatControl.disabled(reason: presentation.notice?.title ?? "Sending unavailable")
        return ChatSubmitControl(message: off, files: off)
    }

    // MARK: - Parts

    private var banners: [ChatNotice] {
        if let error = store.connectionError {
            return [ChatNotice(
                id: "connection", kind: .connection, title: error,
                symbolName: "antenna.radiowaves.left.and.right"
            )]
        }
        // Placeholder rows already show unrecognized items in place; content
        // that could not be placed at all is only visible here.
        let skipped = store.decodeDiagnostics.droppedItems + store.decodeDiagnostics.undecodableFrames
        guard skipped > 0 else { return [] }
        return [ChatNotice(
            id: "skipped-updates", kind: .information,
            title: "Some updates need a newer version of \(host.appName) (\(skipped) skipped).",
            symbolName: "arrow.down.app.dashed"
        )]
    }

    private func paging(tailID: String?) -> ChatPaging {
        let earlier: ChatPaging.Earlier = if store.hasEarlierRendered {
            .ready
        } else if store.hasMoreBefore {
            .onHost
        } else if store.isHistoryLimitReached {
            .limitReached
        } else {
            .none
        }
        return ChatPaging(
            earlier: earlier,
            hasNewer: store.hasNewerRendered,
            tailID: tailID,
            prependAnchorID: store.prependAnchor
        )
    }

    private var turnControls: ChatTurnControls {
        guard !isReadOnly else { return ChatTurnControls() }
        return ChatTurnControls(
            turnID: store.state?.steerTurnId,
            cancel: store.canCancelTurn ? .enabled : .absent,
            cancelStatus: cancelStatus,
            steer: store.steerableTurnID == nil ? .absent : .enabled
        )
    }

    private var cancelStatus: String? {
        guard let attempt = store.cancelAttempt else { return nil }
        return switch attempt.status {
        case .sending, .accepted: "Stopping…"
        case .refused: attempt.reason ?? "The agent did not stop."
        case .ambiguous: "Stop not confirmed. Check the agent before trying again."
        case .notSent: "Stop was not sent. Reconnect to try again."
        }
    }

    private func operation(_ operation: ConversationOperationPresentation) -> ChatOperation {
        let kind: ChatOperation.Kind = switch operation.kind {
        case .refused: .refused
        case .uncertain: .uncertain
        case .needsReview: .needsReview
        }
        return ChatOperation(
            id: operation.id,
            text: operation.text,
            kind: kind,
            title: operation.title,
            detail: operation.detail,
            actions: isReadOnly ? [] : operation.actions.map { action in
                switch action {
                case .edit: .edit
                case .sendAgain: .sendAgain
                case .dismiss: .dismiss
                }
            }
        )
    }

    private func waitingMessage(_ message: ConversationQueuedMessage) -> ChatWaitingMessage {
        let change: ChatControl = if isReadOnly {
            .absent
        } else if message.canChange {
            .enabled
        } else if store.socketState == .open {
            .disabled(reason: "Another change is still on its way.")
        } else {
            .disabled(reason: "Reconnect to change this message.")
        }
        return ChatWaitingMessage(
            id: message.id,
            text: message.text,
            steer: store.steerableTurnID == nil ? .absent : change,
            edit: change,
            remove: change,
            failure: message.failure
        )
    }

    private var composer: ChatComposerState {
        let presentation = presentation
        var names = Set<String>()
        return ChatComposerState(
            placeholder: host.placeholder,
            isSubmitting: store.isUploadingAttachments,
            submit: Self.submit(presentation),
            sendNotice: presentation.notice.map(Self.notice),
            commands: store.commands.filter { names.insert($0.name).inserted }.map {
                ChatCommand(name: $0.name, description: $0.description, source: $0.source)
            },
            useCommands: canUseCommands ? .enabled : .disabled(reason: "Slash commands need an idle turn."),
            attachments: attachments,
            recording: host.recording,
            menu: host.menu
        )
    }

    private static func notice(_ notice: ConversationSendNotice) -> ChatNotice {
        let kind: ChatNotice.Kind = switch notice.kind {
        case .agentState: .agentState
        case .connection: .connection
        case .unavailable: .unavailable
        }
        return ChatNotice(id: "send", kind: kind, title: notice.title, detail: notice.detail)
    }

    private var attachments: ChatAttachmentTray {
        let isUploading = store.isUploadingAttachments
        let adding: ChatControl = isUploading ? .disabled(reason: "Files are being sent.") : .enabled
        var failure: String?
        if case .failed(let reason) = store.attachmentPhase { failure = reason }
        return ChatAttachmentTray(
            items: store.attachments.map { attachment in
                ChatAttachmentPreview(
                    id: attachment.id.uuidString,
                    name: attachment.name,
                    kind: attachment.kind == .image ? .image : .file,
                    thumbnail: attachment.thumbnail,
                    byteCount: attachment.byteCount,
                    progress: attachment.receipt != nil ? .uploaded : isUploading ? .uploading : .staged,
                    remove: isUploading ? .absent : .enabled
                )
            },
            sources: host.attachmentSources,
            picking: host.attachmentSources.isEmpty ? .absent : adding,
            pasting: host.acceptsPastedFiles ? adding : .absent,
            failure: failure
        )
    }
}

extension ChatPhase {
    init(_ viewState: ConversationViewState) {
        self = switch viewState {
        case .loading: .connecting
        case .starting: .starting
        case .empty, .ready: .idle
        case .working: .working
        case .awaitingInput: .awaitingAnswer
        case .interrupted: .ended
        case .disconnected: .reconnecting
        case .failed: .unavailable
        }
    }
}
