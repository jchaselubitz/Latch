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
        snapshot(quote: LatchChatQuoteSlot())
    }

    /// Builds the snapshot with the quote staged beside this draft.
    public func snapshot(quote: LatchChatQuoteSlot) -> ChatSnapshot {
        let viewState = viewState
        // A message still waiting is drawn with its controls above the
        // composer, not as something already said: its own row, a row held
        // back until its receipt names it, and the optimistic row of a send
        // the host queued are all left out of the transcript.
        let waiting = store.waitingMessages
        let hiddenIDs = store.waitingItemIDs.union(pendingSteerItemIDs)
        let items = hiddenIDs.isEmpty ? store.items : store.items.filter { !hiddenIDs.contains($0.id) }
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
        let input: ChatInput = if let readOnly = host.readOnly {
            .readOnly(readOnly)
        } else if !store.isWritable {
            .readOnly(ChatNotice(id: "read-only", kind: .readOnly, title: "This device can only read this conversation."))
        } else {
            .composer(composer)
        }
        var snapshot = ChatSnapshot(
            conversationID: store.sessionID,
            phase: ChatPhase(viewState),
            statusLine: viewState.statusLine(
                in: transcript, turnOutcome: store.turnOutcome,
                stoppedBy: store.state?.turnInterruption?.requester
            ),
            banners: banners,
            openingContext: host.openingContext,
            turns: transcript.turns.map(mapping.turn),
            paging: paging(tailID: items.last?.id),
            turnControls: turnControls,
            backgroundTaskCount: Int(store.state?.backgroundWork?.count ?? 0),
            sessionFacts: ConversationSessionFacts.line(store.state, includingModelAndContext: false),
            operations: ConversationOperationPresentation.rows(for: store.operations).map(operation)
                + store.hostQueueRefusals.compactMap(hostQueueRefusal)
                + (isReadOnly ? [] : store.returnedTexts.map(returnedText)),
            waiting: waiting.map(waitingMessage),
            input: input
        )
        snapshot.pendingSteers = store.pendingSteers.map {
            ChatPendingSteer(id: $0.id, status: $0.isChecking ? .checking : .steering)
        }
        snapshot.modelName = ConversationSessionFacts.model(store.state)
        snapshot.contextUsage = ConversationSessionFacts.contextPercent(store.state)
            .map { ChatContextUsage(percent: $0) }
        #if LATCH_CHATKIT_MESSAGE_ACTIONS
        snapshot.messageActions.useAsDraft = useAsDraftControl(quote: quote)
        #endif
        // A pending request outside the loaded window still reaches the footer.
        if transcript.pendingRequest == nil, store.state?.pendingRequest != nil {
            var snapshot = snapshot
            if let retained = store.pendingRequest {
                let request = ConversationProjection.project(
                    items: [retained], state: store.state, resolveAttempts: store.resolveAttempts
                ).pendingRequest
                snapshot.offWindowPendingRequest = request.map(mapping.request)
            } else if !isReadOnly {
                snapshot.banners.append(ChatNotice(
                    id: "request-unavailable", kind: .unavailable, title: "Request details are unavailable."
                ))
            }
            return snapshot
        }
        return snapshot
    }

    // MARK: - Facts the snapshot and the intents must agree on

    /// A steer the turn has not shown yet is status, not history: it is drawn
    /// from `ChatSnapshot.pendingSteers`, so its optimistic row is left out.
    var pendingSteerItemIDs: Set<String> { Set(store.pendingSteers.map(\.optimisticItemID)) }

    /// The id a returned text's row carries among the operations.
    static func returnedTextRowID(_ id: String) -> String { "returned:\(id)" }

    var isReadOnly: Bool { host.readOnly != nil || !store.isWritable }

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
            canSend: store.canSend
                && (viewState != .working || store.canQueueOnHost),
            sendReason: store.sendReason,
            connectionError: store.connectionError
        )
    }

    private static func submit(_ presentation: ConversationComposerPresentation) -> ChatSubmitControl {
        if presentation.canSend {
            return presentation.hostQueues
                ? ChatSubmitControl(mode: .queueOnHost, files: .disabled(reason: "Files can be sent once the agent is ready."))
                : ChatSubmitControl()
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
            steer: steerControl
        )
    }

    /// Absent where the host offers no turn to steer; held, with the reason,
    /// while the offered turn cannot take a steer yet.
    var steerControl: ChatControl {
        guard !isReadOnly, store.state?.phase == "working", store.state?.steerTurnId != nil else { return .absent }
        if let reason = store.steerHoldReason { return .disabled(reason: reason) }
        return store.steerableTurnID == nil ? .absent : .enabled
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
        // Seeing a message wait and changing it are separate: a host that
        // does not let it change gets no controls, not disabled ones.
        let change: ChatControl = if isReadOnly {
            .absent
        } else if message.canChange {
            .enabled
        } else if let reason = message.holdReason {
            .disabled(reason: reason)
        } else {
            .absent
        }
        let steer: ChatControl = switch steerControl {
        case .absent: .absent
        case .disabled(let reason): change == .absent ? .absent : .disabled(reason: reason)
        case .enabled: change
        }
        let activity: ChatWaitingMessage.Activity = switch message.activity {
        case .waiting: .waiting
        case .withdrawing: .withdrawing
        case .removing: .removing
        case .steering: .steering
        case .checking, .handingOff: .checking
        }
        return ChatWaitingMessage(
            id: message.id,
            text: message.text,
            steer: steer,
            edit: change,
            remove: change,
            failure: message.failure,
            location: message.isOnHost ? .host : .device,
            activity: activity
        )
    }

    static func hostQueueRefusalRowID(_ id: String) -> String { "host-queue-refusal:\(id)" }

    private func hostQueueRefusal(_ item: ConversationItem) -> ChatOperation? {
        guard case .message("user", let text, _) = item.kind else { return nil }
        return ChatOperation(
            id: Self.hostQueueRefusalRowID(item.id), text: text, kind: .refused,
            title: "Not sent",
            detail: item.queueDelivery?.reason.map(ConversationSentence.make) ?? "The host did not deliver this message.",
            actions: isReadOnly ? [] : [.edit, .dismiss]
        )
    }

    /// Text a withdrawn message gave back while the draft could not take it.
    /// Edit adds it to the end of the draft once nothing conflicts; Dismiss
    /// forgets it. Nothing sends it.
    private func returnedText(_ returned: ConversationReturnedText) -> ChatOperation {
        ChatOperation(
            id: Self.returnedTextRowID(returned.id),
            text: returned.text,
            kind: .needsReview,
            title: "Returned for editing",
            detail: store.draftConflict.map { $0 + " Then add it to your draft." }
                ?? "Add it to the end of your draft when you are ready.",
            actions: [.edit, .dismiss]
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
            notices: queueTimingNotice(presentation).map { [$0] } ?? [],
            commands: store.commands.filter { names.insert($0.name).inserted }.map {
                ChatCommand(name: $0.name, description: $0.description, source: $0.source)
            },
            useCommands: canUseCommands ? .enabled : .disabled(reason: "Slash commands need an idle turn."),
            attachments: attachments,
            recording: host.recording,
            menu: host.menu,
            quoting: quoting
        )
    }

    /// Says where a queued message waits and when it leaves, using only what
    /// the host offered: its Mac holds it and sends it after this turn or at
    /// the next eligible tool batch. Steer is described only when offered, and
    /// never as stopping the turn. ChatKit 1.2.0's built-in hint says "next
    /// turn" for every Queue, so a next-batch host needs this notice to be
    /// the one that is right.
    private func queueTimingNotice(_ presentation: ConversationComposerPresentation) -> ChatNotice? {
        guard let timing = presentation.hostQueueTiming else { return nil }
        let title = switch timing {
        case .afterTurn: "On Mac · After this turn"
        case .nextEligibleBatch: "On Mac · After the next eligible tool batch"
        }
        let steer = steerControl.isOffered
            ? "Steer sends a message to the running turn without stopping it."
            : nil
        return ChatNotice(id: "queue-timing", kind: .information, title: title, detail: steer)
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
