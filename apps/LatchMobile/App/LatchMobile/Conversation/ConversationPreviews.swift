#if DEBUG
import ChatCore
import ChatUI
import LatchChatAdapter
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
    /// A store in one state, with nothing behind it.
    @MainActor
    static func store(_ viewState: ConversationViewState, envelopes: Bool = false) -> ConversationStore {
        var items = conversation
        var phase = "idle"
        var sendReason: String?
        var pending: String?
        var connectionError: String?
        var operations: [ConversationOperation] = []
        var attempts: [ConversationResolveAttempt] = []

        switch viewState {
        case .loading, .empty:
            items = []
        case .starting:
            items = []
            phase = "starting"
        case .ready:
            if envelopes {
                items = file.conversations.envelopes
            } else {
                operations = file.ready.operations.map {
                    ConversationOperation(id: $0.id, text: $0.text, operationEpoch: "e", status: $0.status, reason: $0.reason)
                }
            }
        case .working:
            items += file.working.appended
            phase = "working"
            sendReason = "agent is working"
        case .awaitingInput:
            // One earlier request settled after this phone's answer was
            // refused; the pending one shows only a marker in the transcript.
            items += file.awaitingInput.appended
            phase = "awaiting_input"
            pending = file.awaitingInput.pendingRequest
            attempts = file.awaitingInput.resolveAttempts.map {
                ConversationResolveAttempt(
                    id: $0.id, requestId: $0.requestId, choice: $0.choice,
                    status: $0.status == "refused" ? .refused : .sending, reason: $0.reason
                )
            }
            sendReason = "resolve the pending request first"
        case .interrupted:
            phase = "exited"
            sendReason = "The agent has exited."
        case .disconnected:
            connectionError = "The secure connection closed. Reconnecting…"
        case .failed:
            phase = "unavailable"
            sendReason = "This session's conversation is unavailable."
        }

        return .fixture(
            sessionID: "ses_preview",
            items: items,
            state: viewState == .loading ? nil : state(
                phase: phase, sendReason: sendReason, pendingRequest: pending,
                steerTurnID: viewState == .working ? "turn-1" : nil
            ),
            socketState: viewState == .disconnected ? .reconnecting(attempt: 1) : .open,
            connectionError: connectionError,
            hasMoreBefore: !items.isEmpty,
            operations: operations,
            resolveAttempts: attempts,
            queuedMessages: viewState == .working ? file.working.queued.map {
                ConversationQueuedMessage(id: $0.id, text: $0.text, failure: $0.failure)
            } : []
        )
    }

    private static var conversation: [ConversationItem] { file.conversations.standard }

    /// One scene of `screenshots`, which Overlord Mobile draws too.
    @MainActor
    static func screenshot(_ name: String) -> (store: ConversationStore, scene: Scene)? {
        guard let scene = file.screenshots.first(where: { $0.name == name }) else { return nil }
        let store = ConversationStore.fixture(
            sessionID: "ses_preview",
            items: scene.items,
            state: scene.state,
            queuedMessages: (scene.queued ?? []).map {
                ConversationQueuedMessage(id: $0.id, text: $0.text, failure: $0.failure)
            }
        )
        store.draft = scene.draft
        for file in scene.files ?? [] {
            store.addAttachment(
                ConversationAttachment(
                    name: file.name, data: file.data, kind: file.isImage ? .image : .file,
                    thumbnail: file.isImage ? file.data : nil
                ),
                maximumBytes: nil
            )
        }
        return (store, scene)
    }

    /// What one screenshot shows, whole: both apps build the same screen from
    /// it, so a difference between them is a difference in how they draw.
    struct Scene: Decodable {
        struct Queued: Decodable {
            let id: String
            let text: String
            let failure: String?
        }

        struct File: Decodable {
            let name: String
            let isImage: Bool
            let data: Data
        }

        let name: String
        let state: ConversationState
        let items: [ConversationItem]
        let draft: String
        let queued: [Queued]?
        let files: [File]?
    }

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
        let screenshots: [Scene]
        let ready: Ready
        let working: Working
        let awaitingInput: AwaitingInput
    }

    private static func state(
        phase: String, sendReason: String?, pendingRequest: String?, steerTurnID: String?
    ) -> ConversationState {
        decode([
            "phase": phase,
            "sendMessage": ["enabled": sendReason == nil, "reason": sendReason.map { $0 as Any } ?? NSNull()],
            "resolveRequest": ["enabled": pendingRequest != nil],
            "pendingRequest": pendingRequest.map { $0 as Any } ?? NSNull(),
            "steerTurnId": steerTurnID.map { $0 as Any } ?? NSNull(),
            "connector": ["id": "preview", "version": "1"],
        ])
    }

    private static func decode<T: Decodable>(_ object: [String: Any]) -> T {
        let data = try! JSONSerialization.data(withJSONObject: object)
        return try! JSONDecoder().decode(T.self, from: data)
    }
}

/// A stand-alone screen for one state, with its own draft.
struct ConversationStatePreview: View {
    let attachmentPhase: ConversationAttachmentPhase?
    /// The screen's dictation; previews default to a build without it.
    var makeDictation: @MainActor () -> any ComposerDictationService = { UnofferedComposerDictation() }
    @State private var store: ConversationStore

    init(
        viewState: ConversationViewState,
        draft: String = "Half-written follow-up kept across states",
        attachmentPhase: ConversationAttachmentPhase? = nil,
        showsEnvelopes: Bool = false,
        makeDictation: @escaping @MainActor () -> any ComposerDictationService = { UnofferedComposerDictation() }
    ) {
        self.makeDictation = makeDictation
        self.attachmentPhase = attachmentPhase
        let store = ConversationPreviewFixtures.store(viewState, envelopes: showsEnvelopes)
        store.draft = draft
        if attachmentPhase != nil {
            for file in [
                ConversationAttachment(name: "screenshot.png", data: Data(count: 4), kind: .image),
                ConversationAttachment(name: "crash-report.txt", data: Data(count: 4), kind: .file),
            ] { store.addAttachment(file, maximumBytes: nil) }
        }
        _store = State(initialValue: store)
    }

    /// One of the scenes shared with Overlord Mobile.
    init?(screenshot name: String) {
        guard let (store, _) = ConversationPreviewFixtures.screenshot(name) else { return nil }
        attachmentPhase = nil
        // Overlord Mobile always offers dictation, so this does too.
        makeDictation = { FakeComposerDictation() }
        _store = State(initialValue: store)
    }

    /// Chat components name no provider, previews included; the real
    /// placeholder comes from the session's connector.
    private var adapter: LatchChatAdapter {
        LatchChatAdapter(store: store, host: LatchChatHost(
            placeholder: "Message the agent",
            attachmentSources: ChatAttachmentSource.available,
            acceptsPastedFiles: true,
            menu: ComposerPreviewCase.menu
        ))
    }

    /// The store reaches its upload states only by uploading, so previews
    /// set them on the snapshot.
    private var snapshot: ChatSnapshot {
        var snapshot = adapter.snapshot
        guard let attachmentPhase, case .composer(var composer) = snapshot.input else { return snapshot }
        switch attachmentPhase {
        case .idle:
            break
        case .uploading:
            composer.isSubmitting = true
            for index in composer.attachments.items.indices {
                composer.attachments.items[index].progress = .uploading
                composer.attachments.items[index].remove = .absent
            }
        case .failed(let reason):
            composer.attachments.failure = reason
        }
        snapshot.input = .composer(composer)
        return snapshot
    }

    var body: some View {
        let snapshot = snapshot
        NavigationStack {
            ConversationScreen(
                snapshot: snapshot,
                draft: $store.draft,
                addFile: { store.addAttachment($0, maximumBytes: nil) },
                makeDictation: makeDictation,
                perform: { adapter.perform($0) }
            )
            .safeAreaInset(edge: .top, spacing: 0) {
                SessionChromeBar(
                    title: "latch-mobile",
                    status: snapshot.statusLine,
                    statusIdentifier: "conversation.toolbar.status",
                    showDetails: {}
                )
            }
            .toolbar(.hidden, for: .navigationBar)
        }
    }
}

/// One composer on its own, with its own draft.
struct ComposerPreviewCase: View {
    static let menu = [
        ChatHostAction(id: "terminal", title: "Take terminal", symbolName: "terminal"),
        ChatHostAction(id: "stop", title: "Stop session", symbolName: "stop.circle", isDestructive: true),
    ]

    let title: String
    let state: ChatComposerState
    let turn: ChatTurnControls
    @State private var draft: String

    init(
        _ title: String,
        draft: String = "",
        submit: ChatSubmitControl = ChatSubmitControl(),
        showsFiles: Bool = false,
        canStop: Bool = false,
        stopStatus: String? = nil,
        recording: ChatRecordingState = ChatRecordingState()
    ) {
        self.title = title
        state = ChatComposerState(
            placeholder: "Message the agent",
            submit: submit,
            attachments: ChatAttachmentTray(
                items: showsFiles ? [
                    ChatAttachmentPreview(id: "image", name: "screenshot.png", kind: .image),
                    ChatAttachmentPreview(id: "file", name: "crash-report.txt", kind: .file),
                ] : [],
                sources: ChatAttachmentSource.available,
                picking: .enabled
            ),
            recording: recording,
            menu: Self.menu
        )
        turn = ChatTurnControls(cancel: canStop ? .enabled : .absent, cancelStatus: stopStatus)
        _draft = State(initialValue: draft)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 24)
            ChatComposer(state: state, turn: turn, draft: $draft, onIntent: { _ in })
        }
    }
}

/// Every composer state on one screen, over a busy background so the glass
/// reads as glass.
struct ComposerPreviewGallery: View {
    /// Only the dictation states, for the screenshot harness.
    var dictationOnly = false

    private static let working = ChatSubmitControl(
        mode: .queueOnDevice, files: .disabled(reason: "Files can be sent once the agent is ready.")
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
        ComposerPreviewCase("Queued", draft: "Then open a PR.", submit: Self.working)
        ComposerPreviewCase("Running, empty: Stop replaces Send", submit: Self.working, canStop: true)
        ComposerPreviewCase("Running, draft: Send beside Stop", draft: "Also run the migration tests.", submit: Self.working, canStop: true, stopStatus: "Stopping…")
        ComposerPreviewCase("Attachments staged", draft: "What does this crash mean?", showsFiles: true)
    }

    @ViewBuilder
    private var dictationCases: some View {
        ComposerPreviewCase("Dictation idle", draft: "Then open a PR.", recording: .init(phase: .idle))
        ComposerPreviewCase("Dictation preparing", draft: "Then open a PR.", recording: .init(phase: .preparing))
        ComposerPreviewCase("Dictation listening: record bar", draft: "Then open a PR.", canStop: true, recording: .init(phase: .listening, level: 0.6))
        ComposerPreviewCase("Dictation transcribing: Send disabled", draft: "Then open a PR.", recording: .init(phase: .transcribing))
        ComposerPreviewCase(
            "Dictation unavailable",
            draft: "Then open a PR.",
            recording: .init(phase: .unavailable("Microphone access is off. Turn it on in Settings."))
        )
        ComposerPreviewCase(
            "Dictation fell back to Apple",
            draft: "Then open a PR and run the migration tests.",
            recording: .init(phase: .idle, notice: "Used Apple's on-device recognizer. Download the speech model in Settings for better accuracy.")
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

/// Debug-only harness for `Tools/chat-screenshots.sh`: one shared scene drawn
/// by the chat screen, as Overlord Mobile's `ChatScreenshotHarness` draws it
/// in both of its conversations.
///
///     -ChatScreenshot <scene>          a scene of `PreviewConversations.json`
///     -ChatScreenshotTheme matched     ChatKit's own colors and system fonts,
///                                      set outright; otherwise the app's look
///     -ChatScreenshotColumn split      half of the screen, as in Split View
///
/// Not compiled into Release builds.
struct ChatScreenshotHarness: View {
    let scene: String
    let isMatched: Bool
    let isSplit: Bool

    static var current: ChatScreenshotHarness? {
        let defaults = UserDefaults.standard
        guard let scene = defaults.string(forKey: "ChatScreenshot") else { return nil }
        return ChatScreenshotHarness(
            scene: scene,
            isMatched: defaults.string(forKey: "ChatScreenshotTheme") == "matched",
            isSplit: defaults.string(forKey: "ChatScreenshotColumn") == "split"
        )
    }

    var body: some View {
        GeometryReader { geometry in
            HStack(spacing: 0) {
                themed
                    .frame(width: isSplit ? (geometry.size.width / 2).rounded(.down) : geometry.size.width)
                    .environment(\.horizontalSizeClass, isSplit ? .compact : nil)
                if isSplit { Color.gray.ignoresSafeArea() }
            }
        }
    }

    @ViewBuilder
    private var themed: some View {
        if isMatched {
            conversation
                .chatColors(ChatColors(accent: .blue))
                .chatTypography(.system)
        } else {
            conversation
        }
    }

    @ViewBuilder
    private var conversation: some View {
        if let preview = ConversationStatePreview(screenshot: scene) {
            preview
        } else {
            Text("No scene named \(scene)")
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
