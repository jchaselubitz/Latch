import LatchDictation
import LatchMobileKit
import SwiftUI

/// Everything the chat screen draws, read from the store once per update.
///
/// Components below take these values and plain closures rather than the
/// store, so each one can be previewed in any state without a connection.
struct ConversationScreenContent {
    /// Messages waiting for the agent, on the host or this phone, oldest first.
    var queued: [ConversationQueuedMessage] = []
    var commands: [AdvertisedCommand] = []
    var canUseSlashCommands = false
    var canCancelTurn = false
    var steerableTurnID: String?
    var cancelStatus: String? = nil
    var backgroundTaskCount: UInt32 = 0
    /// Model, effort, permission mode and context usage, when known.
    var sessionFacts: String? = nil
    var viewState: ConversationViewState
    var transcript: ConversationTranscriptPresentation
    /// Hub phase plus the newest live tool, when the phase is working.
    var statusLine: String?
    /// The newest rendered item, whose change means something was appended.
    var tailItemID: String?
    var prependAnchor: String?
    var paging: ConversationPaging
    /// Sends whose outcome needs the person; still-sending ones are omitted.
    var operations: [ConversationOperationPresentation]
    var composer: ConversationComposerPresentation
    var canResolve: Bool
    var resolveReason: String?
    var connectionError: String?
    /// Updates that could not be placed at all; placeholders cover the rest.
    var skippedUpdates: Int
}

struct ConversationPaging: Equatable {
    var hasEarlierRendered = false
    var hasMoreBefore = false
    var isHistoryLimitReached = false
    var hasNewerRendered = false
}

struct ConversationScreenActions {
    var cancelTurn: () -> Void = {}
    var loadOlder: () -> Void = {}
    var showNewer: () -> Void = {}
    var send: (String) -> Void = { _ in }
    var steerDraft: (String) -> Void = { _ in }
    var steerQueued: (String, String) -> Void = { _, _ in }
    /// Sends an operation's text again as a new operation.
    var retry: (String) -> Void = { _ in }
    /// Returns an operation's text to the draft.
    var edit: (String) -> Void = { _ in }
    var dismiss: (String) -> Void = { _ in }
    /// Returns a queued message's text to the draft.
    var editQueued: (String) -> Void = { _ in }
    var removeQueued: (String) -> Void = { _ in }
    var resolve: (_ requestID: String, _ choice: String) -> Void = { _, _ in }
    var resolveOption: (String, String, String?, [String: ConversationJSONValue]?) -> Void = { _, _, _, _ in }
    var resolveQuestions: (_ requestID: String, _ answers: [String: String]) -> Void = { _, _ in }
}

extension ConversationScreenContent {
    /// Reading the store here is what subscribes the screen to its changes.
    @MainActor
    init(store: ConversationStore) {
        let diagnostics = store.decodeDiagnostics
        let viewState = ConversationViewState(store: store)
        // A message still waiting is drawn with its controls above the
        // composer, not as something already said.
        let waiting = store.waitingMessages
        let waitingIDs = Set(waiting.map(\.id))
        let items = waitingIDs.isEmpty ? store.items : store.items.filter { !waitingIDs.contains($0.id) }
        self.init(
            viewState: viewState,
            transcript: ConversationProjection.project(
                items: items,
                state: store.state,
                operations: store.operations,
                resolveAttempts: store.resolveAttempts
            ),
            statusLine: nil,
            tailItemID: items.last?.id,
            prependAnchor: store.prependAnchor,
            paging: ConversationPaging(
                hasEarlierRendered: store.hasEarlierRendered,
                hasMoreBefore: store.hasMoreBefore,
                isHistoryLimitReached: store.isHistoryLimitReached,
                hasNewerRendered: store.hasNewerRendered
            ),
            operations: ConversationOperationPresentation.rows(for: store.operations),
            composer: .derive(
                viewState: viewState,
                state: store.state,
                canSend: store.canSend,
                sendReason: store.sendReason,
                connectionError: store.connectionError
            ),
            canResolve: store.canResolve,
            resolveReason: store.resolveReason,
            connectionError: store.connectionError,
            skippedUpdates: diagnostics.droppedItems + diagnostics.undecodableFrames
        )
        queued = waiting
        backgroundTaskCount = store.state?.backgroundWork?.count ?? 0
        sessionFacts = ConversationSessionFacts.line(store.state)
        canCancelTurn = store.canCancelTurn
        steerableTurnID = store.steerableTurnID
        commands = store.commands
        canUseSlashCommands = ConversationComposerChrome.canUseSlashCommands(
            viewState: viewState, state: store.state, canSend: store.canSend && store.socketState == .open
        )
        if let attempt = store.cancelAttempt {
            switch attempt.status {
            case .sending, .accepted: cancelStatus = "Stopping…"
            case .refused: cancelStatus = attempt.reason ?? "The agent did not stop."
            case .ambiguous: cancelStatus = "Stop not confirmed. Check the agent before trying again."
            case .notSent: cancelStatus = "Stop was not sent. Reconnect to try again."
            }
        }
        statusLine = viewState.statusLine(in: transcript, turnOutcome: store.turnOutcome)
    }
}

extension ConversationViewState {
    @MainActor
    init(store: ConversationStore) {
        self = .derive(
            socketState: store.socketState,
            connectionError: store.connectionError,
            state: store.state,
            hasItems: !store.items.isEmpty
        )
    }
}

extension ConversationScreenActions {
    @MainActor
    init(store: ConversationStore) {
        self.init(
            cancelTurn: { store.cancelTurn() },
            loadOlder: { store.loadOlder() },
            showNewer: { store.showNewer() },
            send: { store.send(text: $0) },
            steerDraft: { store.steerDraft(expectedTurnID: $0) },
            steerQueued: { store.steerQueuedMessage($0, expectedTurnID: $1) },
            retry: { store.retry($0) },
            edit: { store.editOperation($0) },
            dismiss: { store.dismissOperation($0) },
            editQueued: { store.editQueuedMessage($0) },
            removeQueued: { store.removeQueuedMessage($0) },
            resolve: { store.resolve(requestID: $0, choice: $1) },
            resolveOption: { store.resolve(requestID: $0, optionID: $1, text: $2, form: $3) },
            resolveQuestions: { store.resolve(requestID: $0, answers: $1) }
        )
    }
}

/// The conversation itself: transcript, delivery outcomes, and one input
/// surface, with connection status pinned above.
///
/// The input surface floats over the bottom of the transcript as a safe-area
/// inset rather than taking a slot beneath it, so the transcript scrolls
/// under it and its newest row always settles just above the field.
///
/// While the host waits on a request, its controls replace the composer: the
/// request is the one thing to answer, and it appears in full only there. The
/// draft is kept underneath and comes back with the composer.
struct ConversationScreen: View {
    let content: ConversationScreenContent
    let actions: ConversationScreenActions
    @Binding var draft: String
    @FocusState.Binding var composerFocused: Bool
    var placeholder = "Message"
    var sessionActions = ConversationSessionActions()
    var attachments = ConversationAttachmentControls()
    /// Which session this is; dictation resets when it changes.
    var sessionID: String?
    /// Builds the screen's dictation service, once. Builds without
    /// DictationKit get one that is never offered, so no mic shows.
    var makeDictation: @MainActor () -> any ComposerDictationService = LatchDictation.makeComposerService

    /// Autofocus is decided once, the first time the screen knows enough.
    @State private var consideredFocus = false
    /// Speech-to-text for the composer's mic, owned once per screen. Local to
    /// this phone: it works with the Mac offline and never sends anything;
    /// its text only lands in the draft.
    @State private var dictation: (any ComposerDictationService)?

    var body: some View {
        ConversationTranscript(
            transcript: content.transcript,
            viewState: content.viewState,
            tailItemID: content.tailItemID,
            prependAnchor: content.prependAnchor,
            paging: content.paging,
            loadOlder: actions.loadOlder,
            showNewer: actions.showNewer
        )
        .safeAreaInset(edge: .top, spacing: 0) {
            ConversationConnectionBanner(error: content.connectionError, skippedUpdates: content.skippedUpdates)
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            inputSurface
        }
        .onAppear {
            considerFocus()
            if dictation == nil { dictation = makeDictation() }
        }
        // A recording or transcription in flight belongs to the screen that
        // started it: leaving, or switching session, abandons it.
        .onDisappear { dictation?.reset() }
        .onChange(of: sessionID) { _, _ in dictation?.reset() }
        // A request replacing the composer takes the record bar with it, so
        // a recording ends there and its text still lands in the draft.
        .onChange(of: content.transcript.pendingRequest != nil) { _, pending in
            if pending { dictation?.stop() }
        }
        .onChange(of: content.viewState) { _, _ in considerFocus() }
    }

    private var inputSurface: some View {
        VStack(spacing: 0) {
            if content.backgroundTaskCount > 0 {
                let count = content.backgroundTaskCount
                Label(count == 1 ? "1 background task running" : "\(count) background tasks running", systemImage: "square.stack")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 4)
            }
            if let facts = content.sessionFacts {
                Text(facts)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .padding(.horizontal, 20)
                    .padding(.top, 2)
                    .frame(maxWidth: ConversationTranscript.maxColumnWidth)
                    .frame(maxWidth: .infinity)
                    .accessibilityIdentifier("conversation.sessionFacts")
            }
            // With a request pending the composer is replaced by its choices,
            // so the stop control keeps its own row there. Otherwise it lives
            // in the composer, in place of the send button.
            if content.transcript.pendingRequest != nil, content.canCancelTurn || content.cancelStatus != nil {
                HStack {
                    if let status = content.cancelStatus { Text(status).font(.caption).foregroundStyle(.secondary) }
                    Spacer()
                    if content.canCancelTurn {
                        Button(action: actions.cancelTurn) { Label("Stop", systemImage: "stop.fill") }
                            .frame(minHeight: 44)
                            .accessibilityLabel("Stop current turn")
                            .accessibilityIdentifier("conversation.stopTurn")
                    }
                }
                .padding(.horizontal, 20)
                .frame(maxWidth: ConversationTranscript.maxColumnWidth)
                .frame(maxWidth: .infinity)
            }
            if !content.operations.isEmpty {
                ConversationOperationRows(operations: content.operations, actions: actions)
            }
            if !content.queued.isEmpty {
                ConversationQueuedRows(messages: content.queued, steerableTurnID: content.steerableTurnID, actions: actions)
                    .frame(maxWidth: ConversationTranscript.maxColumnWidth)
                    .frame(maxWidth: .infinity)
            }
            if let request = content.transcript.pendingRequest {
                ConversationRequestControls(
                    request: request,
                    canResolve: content.canResolve,
                    reason: content.resolveReason,
                    resolve: actions.resolve,
                    resolveQuestions: actions.resolveQuestions,
                    resolveOption: actions.resolveOption
                )
                .id(request.requestId)
                .frame(maxWidth: ConversationTranscript.maxColumnWidth)
                .frame(maxWidth: .infinity)
            } else {
                ConversationComposer(
                    draft: $draft,
                    focused: $composerFocused,
                    presentation: content.composer,
                    placeholder: placeholder,
                    sessionActions: sessionActions,
                    attachments: attachments,
                    commands: content.commands,
                    canUseSlashCommands: content.canUseSlashCommands,
                    stopTurn: content.canCancelTurn ? actions.cancelTurn : nil,
                    stopStatus: content.cancelStatus,
                    dictation: dictation.flatMap { ConversationDictationControls(service: $0, draft: $draft) },
                    steer: content.steerableTurnID.map { turnID in { actions.steerDraft(turnID) } },
                    send: actions.send
                )
                // Matches the transcript's readable column on iPad; the fade
                // below still spans the full width.
                .frame(maxWidth: ConversationTranscript.maxColumnWidth)
                .frame(maxWidth: .infinity)
                // A soft fade rather than a bar: the field floats, and the
                // transcript passing beneath it stays out of the way.
                .background {
                    LinearGradient(
                        stops: [
                            .init(color: Color(.systemBackground).opacity(0), location: 0),
                            .init(color: Color(.systemBackground).opacity(0.92), location: 0.45),
                        ],
                        startPoint: .top,
                        endPoint: .bottom
                    )
                    .ignoresSafeArea(edges: .bottom)
                }
            }
        }
    }

    /// Raises the keyboard on arrival only when the next move is the
    /// person's; a conversation still loading waits until it has loaded.
    private func considerFocus() {
        guard !consideredFocus, content.viewState != .loading else { return }
        consideredFocus = true
        guard content.transcript.pendingRequest == nil,
              ConversationComposerChrome.shouldFocusOnOpen(
                  canSend: content.composer.canSend,
                  transcript: content.transcript
              ) else { return }
        composerFocused = true
    }
}
