import ChatCore
import ChatUI
import LatchChatAdapter
import LatchMobileKit
import SwiftUI

/// Hub-owned conversation rendering. The view does not fold transcript records
/// or decide whether an interaction is allowed; those answers arrive in the
/// store's pushed state over the one v2 socket.
///
/// This file owns the session lifecycle and the terminal fallbacks. ChatKit
/// draws the conversation, `LatchChatAdapter` tells it what the store holds and
/// carries out what it asks for, and `ConversationScreen` adds the file pickers
/// and dictation.
///
/// Opening a conversation observes the session; it does not take it. No
/// terminal socket is opened, the PTY is not resized, and the owner check is
/// not raised: sends and answers travel through the Hub, which validates them
/// against the screen at the last moment. The terminal is taken only by the
/// explicit Take terminal item in the composer's "+" menu
/// (docs/DECISION_CONVERSATION_GEOMETRY.md).
struct ChatView: View {
    let session: SessionSummary

    @Environment(AppModel.self) private var appModel
    @State private var store: ConversationStore?
    @State private var takingTerminal = false
    @State private var showingDetails = false
    /// Set while the Stop confirmation is up; ending the agent's work is
    /// never one tap.
    @State private var confirmingStop = false
    @State private var explainingStopGrant = false
    @State private var openingRepository = false
    @State private var intentRefusal: String?
    /// A passage of a reply staged to ask about. Read back only in the
    /// conversation and generation it was staged in, and never kept when
    /// this screen goes; the draft itself lives with the store.
    @State private var quote = LatchChatQuoteSlot()

    /// The newest copy of this session the list has, so Stop disappears once
    /// the Mac reports the session ended.
    private var currentSession: SessionSummary {
        appModel.sessions.first { $0.id == session.id } ?? session
    }

    private func adapter(_ store: ConversationStore) -> LatchChatAdapter {
        // Files are offered only when the Mac serves the attachments route and
        // this device may write messages.
        let takesFiles = appModel.attachmentLimit != nil
        return LatchChatAdapter(store: store, host: LatchChatHost(
            placeholder: session.connector.composerPlaceholder,
            attachmentSources: takesFiles ? ChatAttachmentSource.available : [],
            acceptsPastedFiles: takesFiles,
            menu: menu
        ))
    }

    var body: some View {
        // Nil until the store exists. Read once per update: the status chip
        // and the conversation show the same moment.
        let snapshot = store.map { adapter($0).snapshot(quote: quote) }
        Group {
            if let store, let snapshot {
                conversation(store, snapshot)
            } else if !appModel.linkState.isUsable {
                // Opened while the link is recovering: the store needs a live
                // link, and the task below builds it once the link is back.
                LinkPendingView(
                    possibleCause: "If Chat still doesn't open once your Mac reconnects, Latch on the Mac may need an update."
                )
            } else if appModel.surface.chat {
                ProgressView("Opening conversation…")
            } else {
                terminalFallback(
                    title: "Conversation unavailable",
                    detail: "This Mac does not offer the v2 Conversation Hub."
                )
            }
        }
        // The navigation bar gives way to floating chrome: the transcript
        // scrolls beneath a back button and a status chip, and the chip opens
        // the session's details.
        .sessionChrome(
            session: currentSession,
            status: snapshot?.statusLine,
            showingDetails: $showingDetails,
            details: SessionDetailsActions(
                stop: stopRequest,
                isStopping: isStopping,
                repository: repositoryRequest
            )
        ) {
            SessionChromeBar(
                title: session.headline.primary,
                status: snapshot?.statusLine,
                statusIdentifier: "conversation.toolbar.status",
                showDetails: { showingDetails = true }
            ) {
                if appModel.surface.terminal {
                    Button {
                        takingTerminal = true
                    } label: {
                        FloatingControl(systemImage: "terminal")
                            .foregroundStyle(.primary)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Switch to terminal")
                    .accessibilityHint("Takes this session's terminal from the Mac")
                    .accessibilityIdentifier("conversation.toolbar.terminal")
                } else {
                    EmptyView()
                }
            }
        }
        .navigationDestination(isPresented: $takingTerminal) {
            TerminalView(session: session, autoAttach: currentSession.isRunning)
                .pushedOverSessionColumn()
        }
        .navigationDestination(isPresented: $openingRepository) {
            RepositoryView(folder: session.cwd)
                .pushedOverSessionColumn()
        }
        .sessionStopPrompts(
            session: currentSession,
            confirming: $confirmingStop,
            explainingGrant: $explainingStopGrant
        )
        .alert("Action unavailable", isPresented: Binding(
            get: { intentRefusal != nil },
            set: { if !$0 { intentRefusal = nil } }
        )) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(intentRefusal ?? "")
        }
        .task(id: appModel.linkState.isUsable) {
            guard store == nil else { return }
            store = appModel.conversationStore(for: session)
            store?.start()
        }
    }

    @ViewBuilder
    private func conversation(_ store: ConversationStore, _ snapshot: ChatSnapshot) -> some View {
        if ConversationSupport.derive(state: store.state) == .unavailable {
            terminalFallback(
                title: "Conversation unsupported",
                detail: "This session's connector cannot provide a conversation."
            )
        } else {
            // Use the submit mode that drew this composer. This also works
            // with ChatKit versions that omit the destination from the intent.
            let offeredSubmitMode: ChatSubmitControl.Mode? = if case .composer(let composer) = snapshot.footer {
                composer.submit.mode
            } else {
                nil
            }
            let generation = store.generation
            let operationEpoch = store.operationEpoch
            ConversationScreen(
                snapshot: snapshot,
                draft: Binding(get: { store.draft }, set: { store.draft = $0 }),
                quote: Binding(
                    get: { quote.quote(in: adapter(store).quoteScope) },
                    set: { quote.stage($0, in: adapter(store).quoteScope) }
                ),
                addFile: { store.addAttachment($0, maximumBytes: appModel.attachmentLimit) },
                perform: { intent in
                    guard self.store === store, store.sessionID == session.id else { return }
                    guard store.generation == generation, store.operationEpoch == operationEpoch else {
                        intentRefusal = adapter(store).refusalExplanation(for: intent, conversationChanged: true)
                        return
                    }
                    perform(intent, on: store, offeredSubmitMode: offeredSubmitMode)
                }
            )
            // Above the transcript, so it shows wherever the reader is.
            .safeAreaInset(edge: .top, spacing: 0) {
                if let card = appModel.attentionChatCard(
                    for: currentSession,
                    hubRequestPending: store.state.map { $0.pendingRequest != nil }
                ) {
                    AttentionChatCardView(card: card) { takingTerminal = true }
                }
            }
        }
    }

    /// The composer's "+" menu, holding only what this phone can do here.
    /// Stop stays offered without the grant so the alert can say what to
    /// change on the Mac, the same bargain the session list makes.
    private var menu: [ChatHostAction] {
        var actions: [ChatHostAction] = []
        if appModel.surface.terminal {
            actions.append(ChatHostAction(
                id: MenuAction.takeTerminal.rawValue, title: "Take terminal", symbolName: "terminal",
                hint: "Opens the live terminal here and detaches it from your Mac."
            ))
        }
        if repositoryRequest != nil {
            actions.append(ChatHostAction(
                id: MenuAction.openRepository.rawValue, title: "Open repository", symbolName: "arrow.triangle.branch",
                hint: "Shows this folder's Git repository. It does not attach."
            ))
        }
        if SessionDeepLink.url(forSession: session.id) != nil {
            actions.append(ChatHostAction(
                id: MenuAction.copyLink.rawValue, title: "Copy session link", symbolName: "link",
                hint: "Copies a latch:// link that opens this session."
            ))
        }
        if stopRequest != nil {
            actions.append(ChatHostAction(
                id: MenuAction.stop.rawValue, title: isStopping ? "Stopping…" : "Stop session", symbolName: "stop.circle",
                isDestructive: true, control: isStopping ? .disabled(reason: "The session is stopping.") : .enabled
            ))
        }
        return actions
    }

    private enum MenuAction: String {
        case takeTerminal, openRepository, copyLink, stop
    }

    private func perform(
        _ intent: ChatIntent, on store: ConversationStore, offeredSubmitMode: ChatSubmitControl.Mode?
    ) {
        guard case .hostAction(let id) = intent else {
            let adapter = adapter(store)
            if adapter.perform(intent, quote: &quote, offeredSubmitMode: offeredSubmitMode) == .refused {
                intentRefusal = adapter.refusalExplanation(for: intent)
            }
            return
        }
        switch MenuAction(rawValue: id) {
        case .takeTerminal: takingTerminal = true
        case .openRepository: repositoryRequest?()
        case .copyLink: UIPasteboard.general.url = SessionDeepLink.url(forSession: session.id)
        // Asks first; nothing is sent before the person confirms.
        case .stop: stopRequest?()
        case nil: break
        }
    }

    /// Offered whenever the Mac serves the Git routes; the repository screen
    /// itself asks for the owner and says if the folder is not in one.
    private var repositoryRequest: (() -> Void)? {
        guard appModel.advertisesGit else { return nil }
        return { openingRepository = true }
    }

    private var stopRequest: (() -> Void)? {
        appModel.stopRequest(
            for: currentSession,
            confirm: { confirmingStop = true },
            explainGrant: { explainingStopGrant = true }
        )
    }

    private var isStopping: Bool {
        appModel.stoppingSessionIDs.contains(session.id)
    }

    /// Both dead ends keep their explanation and gain a way out.
    ///
    /// Telling someone to walk to their Mac, on a session that is live,
    /// reachable and already authenticated, is what this feature exists to
    /// remove — so the button appears whenever this device's grant and the
    /// Mac's routes actually allow a terminal, and the old sentence about
    /// attaching on the Mac stays only for the case where they do not.
    @ViewBuilder
    private func terminalFallback(title: String, detail: String) -> some View {
        if appModel.surface.terminal {
            ContentUnavailableView {
                Label(title, systemImage: "terminal")
            } description: {
                Text(detail + " You can take the session's terminal here instead; that detaches it from your Mac.")
            } actions: {
                NavigationLink("Take terminal") {
                    TerminalView(session: session, autoAttach: session.isRunning)
                        .pushedOverSessionColumn()
                }
                .buttonStyle(.borderedProminent)
            }
        } else {
            ContentUnavailableView(
                title,
                systemImage: "terminal",
                description: Text(detail + " Use `latch attach` on the Mac for this session.")
            )
        }
    }
}
