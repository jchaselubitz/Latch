#if DEBUG
import LatchDictation
import LatchMobileKit
import SwiftUI

/// View-state previews for the chat screen: one per `ConversationViewState`.
///
/// The synthetic conversations live in `PreviewConversations.json`, which
/// Overlord Mobile can load too. Items there are wire JSON, decoded the same
/// way the socket receives them, so a preview cannot show a shape the contract
/// does not allow. The prose is abbreviated from the captured fixture corpus.
enum ConversationPreviewFixtures {
    static func content(_ viewState: ConversationViewState, envelopes: Bool = false) -> ConversationScreenContent {
        let items: [ConversationItem]
        var pending: String?
        var operations: [ConversationOperation] = []
        var attempts: [ConversationResolveAttempt] = []
        var connectionError: String?
        var canSend = true
        var sendReason: String?

        switch viewState {
        case .loading, .starting, .empty:
            items = []
            canSend = viewState != .loading
            sendReason = viewState == .loading ? "Waiting for conversation state" : nil
        case .ready:
            items = envelopes ? file.conversations.envelopes : conversation
            operations = envelopes ? [] : file.ready.operations.map {
                ConversationOperation(id: $0.id, text: $0.text, operationEpoch: "e", status: $0.status, reason: $0.reason)
            }
        case .working:
            items = conversation + file.working.appended
            canSend = false
            sendReason = "agent is working"
        case .awaitingInput:
            // One earlier request settled after this phone's answer was
            // refused; the pending one shows only a marker in the transcript.
            items = conversation + file.awaitingInput.appended
            pending = file.awaitingInput.pendingRequest
            attempts = file.awaitingInput.resolveAttempts.map {
                ConversationResolveAttempt(
                    id: $0.id, requestId: $0.requestId, choice: $0.choice,
                    status: $0.status == "refused" ? .refused : .sending, reason: $0.reason
                )
            }
            canSend = false
            sendReason = "resolve the pending request first"
        case .interrupted:
            items = conversation
            canSend = false
            sendReason = "The agent has exited."
        case .disconnected:
            items = conversation
            connectionError = "The secure connection closed. Reconnecting…"
        case .failed:
            items = conversation
            canSend = false
            sendReason = "This session's conversation is unavailable."
        }

        let state = viewState == .loading ? nil : state(pendingRequest: pending)
        let transcript = ConversationProjection.project(
            items: items, state: state, operations: operations, resolveAttempts: attempts
        )
        return ConversationScreenContent(
            queued: viewState == .working ? file.working.queued.map {
                ConversationQueuedMessage(id: $0.id, text: $0.text, failure: $0.failure)
            } : [],
            steerableTurnID: viewState == .working ? "turn-1" : nil,
            viewState: viewState,
            transcript: transcript,
            statusLine: viewState.statusLine(in: transcript),
            tailItemID: items.last?.id,
            prependAnchor: nil,
            paging: ConversationPaging(hasMoreBefore: !items.isEmpty),
            operations: ConversationOperationPresentation.rows(for: operations),
            composer: .derive(
                viewState: viewState, state: state, canSend: canSend,
                sendReason: sendReason, connectionError: connectionError
            ),
            canResolve: pending != nil,
            resolveReason: pending == nil ? "no pending request" : nil,
            connectionError: connectionError,
            skippedUpdates: 0
        )
    }

    static var conversation: [ConversationItem] { file.conversations.standard }

    private static let file: File = {
        let url = Bundle.main.url(forResource: "PreviewConversations", withExtension: "json")!
        return try! JSONDecoder().decode(File.self, from: Data(contentsOf: url))
    }()

    private struct File: Decodable {
        struct Conversations: Decodable {
            let standard: [ConversationItem]
            /// Harness markup the agent files as user turns, as it arrives:
            /// each is drawn as a card, never as raw tags in the person's
            /// bubble.
            let envelopes: [ConversationItem]
        }

        struct Ready: Decodable {
            struct Operation: Decodable {
                let id: String
                let text: String
                let status: ConversationOperationStatus
                let reason: String?
            }

            let operations: [Operation]
        }

        struct Working: Decodable {
            struct Queued: Decodable {
                let id: String
                let text: String
                let failure: String?
            }

            let appended: [ConversationItem]
            let queued: [Queued]
        }

        /// One earlier request settled after this phone's answer was refused;
        /// the pending one shows only a marker in the transcript.
        struct AwaitingInput: Decodable {
            struct Attempt: Decodable {
                let id: String
                let requestId: String
                let choice: String
                let status: String
                let reason: String?
            }

            let appended: [ConversationItem]
            let pendingRequest: String
            let resolveAttempts: [Attempt]
        }

        let conversations: Conversations
        let ready: Ready
        let working: Working
        let awaitingInput: AwaitingInput
    }

    private static func state(pendingRequest: String?) -> ConversationState {
        decode([
            "phase": pendingRequest == nil ? "idle" : "awaiting_input",
            "sendMessage": ["enabled": pendingRequest == nil],
            "resolveRequest": ["enabled": pendingRequest != nil],
            "pendingRequest": pendingRequest.map { $0 as Any } ?? NSNull(),
            "connector": ["id": "preview", "version": "1"],
        ])
    }

    private static func decode<T: Decodable>(_ object: [String: Any]) -> T {
        let data = try! JSONSerialization.data(withJSONObject: object)
        return try! JSONDecoder().decode(T.self, from: data)
    }
}

/// A stand-alone screen for one state, with its own draft and focus.
struct ConversationStatePreview: View {
    let viewState: ConversationViewState
    var attachmentPhase: ConversationAttachmentPhase?
    var showsEnvelopes = false
    /// The screen's dictation; previews default to a build without it.
    var makeDictation: @MainActor () -> any ComposerDictationService = { UnofferedComposerDictation() }
    @State private var draft: String
    @State private var attachments: [ConversationAttachment]
    @FocusState private var focused: Bool

    init(
        viewState: ConversationViewState,
        draft: String = "Half-written follow-up kept across states",
        attachmentPhase: ConversationAttachmentPhase? = nil,
        showsEnvelopes: Bool = false,
        makeDictation: @escaping @MainActor () -> any ComposerDictationService = { UnofferedComposerDictation() }
    ) {
        self.viewState = viewState
        self.showsEnvelopes = showsEnvelopes
        self.makeDictation = makeDictation
        self.attachmentPhase = attachmentPhase
        _draft = State(initialValue: draft)
        _attachments = State(initialValue: attachmentPhase == nil ? [] : [
            ConversationAttachment(name: "screenshot.png", data: Data(count: 4), kind: .image),
            ConversationAttachment(name: "crash-report.txt", data: Data(count: 4), kind: .file),
        ])
    }

    /// Attachment items appear in the "+" menu; the chips appear only in the
    /// states that pass a phase.
    private var attachmentControls: ConversationAttachmentControls {
        ConversationAttachmentControls(
            items: attachments,
            phase: attachmentPhase ?? .idle,
            add: { attachments.append($0) },
            remove: { id in attachments.removeAll { $0.id == id } }
        )
    }

    private var content: ConversationScreenContent {
        ConversationPreviewFixtures.content(viewState, envelopes: showsEnvelopes)
    }

    var body: some View {
        NavigationStack {
            ConversationScreen(
                content: content,
                actions: ConversationScreenActions(),
                draft: $draft,
                composerFocused: $focused,
                // Chat components name no provider, previews included; the
                // real placeholder comes from the session's connector.
                placeholder: "Message the agent",
                sessionActions: ConversationSessionActions(
                    takeTerminal: {},
                    sessionLink: SessionDeepLink.url(forSession: "ses_preview"),
                    stop: {}
                ),
                attachments: attachmentControls,
                sessionID: "ses_preview",
                makeDictation: makeDictation
            )
            .safeAreaInset(edge: .top, spacing: 0) {
                SessionChromeBar(
                    title: "latch-mobile",
                    status: content.statusLine,
                    statusIdentifier: "conversation.toolbar.status",
                    showDetails: {}
                )
            }
            .toolbar(.hidden, for: .navigationBar)
        }
    }
}

/// One composer on its own, with its own draft, focus and staged files.
struct ComposerPreviewCase: View {
    let title: String
    var presentation = ConversationComposerPresentation(canSend: true, notice: nil)
    var canStop = false
    var stopStatus: String?
    var dictation: ConversationDictationControls?
    @State private var draft: String
    @State private var files: [ConversationAttachment]
    @FocusState private var focused: Bool

    init(
        _ title: String,
        draft: String = "",
        presentation: ConversationComposerPresentation = .init(canSend: true, notice: nil),
        files: Int = 0,
        canStop: Bool = false,
        stopStatus: String? = nil,
        dictation: ConversationDictationControls? = nil
    ) {
        self.title = title
        self.presentation = presentation
        self.canStop = canStop
        self.stopStatus = stopStatus
        self.dictation = dictation
        _draft = State(initialValue: draft)
        _files = State(initialValue: Array([
            ConversationAttachment(name: "screenshot.png", data: Data(count: 4), kind: .image),
            ConversationAttachment(name: "crash-report.txt", data: Data(count: 4), kind: .file),
        ].prefix(files)))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 24)
            ConversationComposer(
                draft: $draft,
                focused: $focused,
                presentation: presentation,
                placeholder: "Message the agent",
                sessionActions: ConversationSessionActions(takeTerminal: {}, stop: {}),
                attachments: ConversationAttachmentControls(
                    items: files,
                    add: { files.append($0) },
                    remove: { id in files.removeAll { $0.id == id } }
                ),
                stopTurn: canStop ? {} : nil,
                stopStatus: stopStatus,
                dictation: dictation,
                send: { _ in }
            )
        }
    }
}

/// Every composer state on one screen, over a busy background so the glass
/// reads as glass.
struct ComposerPreviewGallery: View {
    /// Only the dictation states, for the screenshot harness.
    var dictationOnly = false

    private static let working = ConversationComposerPresentation(
        canSend: false, canQueue: true, notice: nil
    )

    var body: some View {
        ScrollView {
            VStack(spacing: 14) {
                if !dictationOnly {
                    generalCases
                }
                dictationCases
            }
            .padding(.vertical, 16)
        }
        .background {
            LinearGradient(
                colors: [.orange.opacity(0.35), .purple.opacity(0.25), .blue.opacity(0.3)],
                startPoint: .topLeading, endPoint: .bottomTrailing
            )
            .ignoresSafeArea()
        }
    }

    @ViewBuilder
    private var generalCases: some View {
        ComposerPreviewCase("Empty")
        ComposerPreviewCase(
            "Draft",
            draft: "Check the deploy logs once the redeploy finishes, then tell me whether the gateway still sees port 4310."
        )
        ComposerPreviewCase("Queued", draft: "Then open a PR.", presentation: Self.working)
        ComposerPreviewCase("Running, empty: Stop replaces Send", presentation: Self.working, canStop: true)
        ComposerPreviewCase("Running, draft: Send beside Stop", draft: "Also run the migration tests.", presentation: Self.working, canStop: true, stopStatus: "Stopping…")
        ComposerPreviewCase("Attachments staged", draft: "What does this crash mean?", files: 2)
    }

    @ViewBuilder
    private var dictationCases: some View {
        ComposerPreviewCase("Dictation idle", draft: "Then open a PR.", dictation: .init(phase: .idle))
        ComposerPreviewCase("Dictation preparing", draft: "Then open a PR.", dictation: .init(phase: .preparing))
        ComposerPreviewCase("Dictation listening: record bar", draft: "Then open a PR.", canStop: true, dictation: .init(phase: .listening, level: 0.6))
        ComposerPreviewCase("Dictation transcribing: Send disabled", draft: "Then open a PR.", dictation: .init(phase: .transcribing))
        ComposerPreviewCase(
            "Dictation unavailable",
            draft: "Then open a PR.",
            dictation: .init(phase: .unavailable("Microphone access is off. Turn it on in Settings."))
        )
        ComposerPreviewCase(
            "Dictation fell back to Apple",
            draft: "Then open a PR and run the migration tests.",
            dictation: .init(phase: .idle, notice: "Used Apple's on-device recognizer. Download the speech model in Settings for better accuracy.")
        )
    }
}

/// A stand-in dictation service for previews and the screenshot harness:
/// no microphone, a breathing level while "listening", and a fixed sentence
/// appended through the same draft update the real service uses.
@MainActor
@Observable
final class FakeComposerDictation: ComposerDictationService {
    let isOffered = true
    private(set) var phase: ComposerDictationPhase
    private(set) var level: Double = 0
    private(set) var notice: String?
    @ObservationIgnored var transcript = "Run the migration tests again, then open a PR."
    @ObservationIgnored private var work: Task<Void, Never>?
    @ObservationIgnored private var finish: (() -> Void)?

    init(phase: ComposerDictationPhase = .idle, notice: String? = nil) {
        self.phase = phase
        self.notice = notice
        if phase == .listening { breathe() }
    }

    func start(appendingTo draft: String, updateDraft: @escaping @MainActor (String) -> Void) {
        switch phase {
        case .idle, .unavailable: break
        default: return
        }
        notice = nil
        phase = .preparing
        let text = transcript
        finish = { updateDraft(draft.isEmpty ? text : draft + " " + text) }
        work = Task {
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled else { return }
            phase = .listening
            breathe()
        }
    }

    func stop() {
        guard phase == .listening else { return }
        work?.cancel()
        level = 0
        phase = .transcribing
        work = Task {
            try? await Task.sleep(for: .seconds(1))
            guard !Task.isCancelled else { return }
            phase = .idle
            finish?()
            finish = nil
        }
    }

    func reset() {
        work?.cancel()
        finish = nil
        level = 0
        if phase != .idle { phase = .idle }
    }

    private func breathe() {
        work = Task {
            var t = 0.0
            while !Task.isCancelled, phase == .listening {
                level = 0.35 + 0.3 * sin(t)
                t += 0.4
                try? await Task.sleep(for: .milliseconds(66))
            }
        }
    }
}

/// Debug-only screenshot harness for the composer's dictation states,
/// chosen by launch argument:
///
///     -DictationHarness gallery       the dictation composer states, fake controls
///     -DictationHarness gallery-large the same at an accessibility text size
///     -DictationHarness settings      Settings' Dictation section, real installer
///     -DictationHarness <phase>       the chat screen with a fake service in
///                                     idle | listening | transcribing |
///                                     unavailable | fallback
///
/// Not compiled into Release builds.
struct DictationHarness: View {
    let mode: String

    static var current: DictationHarness? {
        let arguments = ProcessInfo.processInfo.arguments
        guard let index = arguments.firstIndex(of: "-DictationHarness"), index + 1 < arguments.count else { return nil }
        return DictationHarness(mode: arguments[index + 1])
    }

    var body: some View {
        if mode == "gallery" {
            ComposerPreviewGallery(dictationOnly: true)
        } else if mode == "gallery-large" {
            ComposerPreviewGallery(dictationOnly: true).dynamicTypeSize(.accessibility3)
        } else if mode == "settings" {
            Form { DictationSettingsSection() }
        } else {
            ConversationStatePreview(viewState: .ready, draft: "Then open a PR.") {
                switch mode {
                case "listening": FakeComposerDictation(phase: .listening)
                case "transcribing": FakeComposerDictation(phase: .transcribing)
                case "unavailable": FakeComposerDictation(phase: .unavailable("Microphone access is off. Turn it on in Settings."))
                case "fallback": FakeComposerDictation(notice: "Used Apple's on-device recognizer. Download the speech model in Settings for better accuracy.")
                default: FakeComposerDictation()
                }
            }
        }
    }
}

#Preview("Dictation, live fake") {
    ConversationStatePreview(viewState: .ready, draft: "") { FakeComposerDictation() }
}

#Preview("Composer states") { ComposerPreviewGallery().preferredColorScheme(.light) }
#Preview("Composer states, dark") { ComposerPreviewGallery().preferredColorScheme(.dark) }
#Preview("Composer states, accessibility text") {
    ComposerPreviewGallery().dynamicTypeSize(.accessibility2)
}

#Preview("Loading") { ConversationStatePreview(viewState: .loading) }
#Preview("Empty") { ConversationStatePreview(viewState: .empty) }
#Preview("Ready") { ConversationStatePreview(viewState: .ready) }
#Preview("Ready, no draft") { ConversationStatePreview(viewState: .ready, draft: "") }
#Preview("Attachments") { ConversationStatePreview(viewState: .ready, draft: "What does this crash mean?", attachmentPhase: .idle) }
#Preview("Attachments uploading") { ConversationStatePreview(viewState: .ready, draft: "", attachmentPhase: .uploading) }
#Preview("Attachment failed") {
    ConversationStatePreview(
        viewState: .ready,
        attachmentPhase: .failed("The attachment did not reach your Mac. The connection was lost.")
    )
}
#Preview("Agent envelopes") { ConversationStatePreview(viewState: .ready, draft: "", showsEnvelopes: true) }
#Preview("Working") { ConversationStatePreview(viewState: .working) }
#Preview("Awaiting input") { ConversationStatePreview(viewState: .awaitingInput) }
#Preview("Interrupted") { ConversationStatePreview(viewState: .interrupted) }
#Preview("Disconnected") { ConversationStatePreview(viewState: .disconnected) }
#Preview("Failed") { ConversationStatePreview(viewState: .failed) }
#endif
