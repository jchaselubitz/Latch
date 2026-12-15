import ChatCore
import ChatUI
import LatchDictation
import LatchMobileKit
import SwiftUI

/// The chat screen: ChatKit draws the conversation, and this supplies what
/// only the app can do for it: file pickers, reading pasted files, and
/// dictation.
///
/// It takes values and plain closures rather than the store, so it can be
/// previewed in any state without a connection.
struct ConversationScreen: View {
    let snapshot: ChatSnapshot
    @Binding var draft: String
    /// The passage staged to ask about, beside the draft. Without one, the
    /// agent's replies offer no quote action.
    var quote: Binding<ChatQuote?>?
    /// Stages a file for the next message. Called only while the snapshot
    /// offers attachments.
    var addFile: (ConversationAttachment) -> Void = { _ in }
    /// Builds the screen's dictation service, once. Builds without
    /// DictationKit get one that is never offered, so no mic shows.
    var makeDictation: @MainActor () -> any ComposerDictationService = LatchDictation.makeComposerService
    /// Carries out everything this screen does not handle itself.
    let perform: (ChatIntent) -> Void

    /// The picker the "+" menu asked for.
    @State private var picking: ChatAttachmentSource?
    /// Speech-to-text for the composer's mic, owned once per screen. Local to
    /// this phone: it works with the Mac offline and never sends anything;
    /// its text only lands in the draft.
    @State private var dictation: (any ComposerDictationService)?

    var body: some View {
        conversation
            .chatEmptyMark { LatchMark().frame(width: 52, height: 72) }
            .attachmentPickers(source: $picking, add: addFile)
            .onAppear {
                if dictation == nil { dictation = makeDictation() }
            }
            // A recording or transcription in flight belongs to the screen
            // that started it: leaving, or switching session, abandons it.
            .onDisappear { dictation?.reset() }
            .onChange(of: snapshot.conversationID) { _, _ in dictation?.reset() }
            // A request replacing the composer takes the record bar with it,
            // so a recording ends there and its text still lands in the draft.
            .onChange(of: snapshot.pendingRequest != nil) { _, pending in
                if pending { dictation?.stop() }
            }
    }

    @ViewBuilder
    private var conversation: some View {
        if let quote {
            ChatConversation(
                snapshot: snapshotWithDictation,
                draft: $draft,
                quote: quote,
                recordingLevel: { dictation?.level ?? 0 },
                onFiles: stage,
                onIntent: handle
            )
        } else {
            ChatConversation(
                snapshot: snapshotWithDictation,
                draft: $draft,
                recordingLevel: { dictation?.level ?? 0 },
                onFiles: stage,
                onIntent: handle
            )
        }
    }

    private var snapshotWithDictation: ChatSnapshot {
        guard let dictation, case .composer(var composer) = snapshot.input else { return snapshot }
        composer.recording = ChatRecordingState(dictation)
        var snapshot = snapshot
        snapshot.input = .composer(composer)
        return snapshot
    }

    private func handle(_ intent: ChatIntent) {
        switch intent {
        case .pickFiles(let source):
            picking = source
        case .recording(.start):
            // The service appends the transcript to this draft, once.
            dictation?.start(appendingTo: draft) { draft = $0 }
        case .recording(.finish):
            dictation?.stop()
        case .recording(.discard):
            dictation?.reset()
        #if LATCH_CHATKIT_MESSAGE_ACTIONS
        case .useAsDraft:
            // Dictation lives on this screen and can change after the menu opens.
            switch dictation?.phase {
            case .preparing, .listening, .transcribing: return
            default: perform(intent)
            }
        #endif
        default:
            perform(intent)
        }
    }

    private func stage(_ files: [ChatPastedFile]) {
        let addFile = addFile
        Task {
            for file in files {
                if let attachment = await ConversationAttachment.load(file) { addFile(attachment) }
            }
        }
    }
}

private extension ChatRecordingState {
    /// Dictation as ChatKit draws it. The level is left out: it changes many
    /// times a second, and only the level meter should follow it.
    @MainActor
    init(_ service: any ComposerDictationService) {
        guard service.isOffered else {
            self.init()
            return
        }
        let phase: ChatRecordingPhase = switch service.phase {
        case .idle: .idle
        case .preparing: .preparing
        case .listening: .listening
        case .transcribing: .transcribing
        case .unavailable(let reason): .unavailable(reason)
        }
        self.init(phase: phase, notice: service.notice)
    }
}

/// The Latch "L": a tall rounded bar with a shorter one along its foot,
/// drawn as a shape so it takes any tint and stays sharp at any size.
struct LatchMark: Shape {
    func path(in rect: CGRect) -> Path {
        // Proportions of the app mark: the stem is ~38% of the width, the
        // foot ~22% of the height.
        let stem = CGRect(x: rect.minX, y: rect.minY, width: rect.width * 0.38, height: rect.height)
        let footHeight = rect.height * 0.22
        let foot = CGRect(x: rect.minX, y: rect.maxY - footHeight, width: rect.width, height: footHeight)
        var path = Path()
        path.addRoundedRect(in: stem, cornerSize: CGSize(width: stem.width / 2, height: stem.width / 2))
        path.addRoundedRect(in: foot, cornerSize: CGSize(width: footHeight / 2, height: footHeight / 2))
        return path
    }
}
