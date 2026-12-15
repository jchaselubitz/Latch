import ChatCore
import XCTest

@testable import LatchChatAdapter
@testable import LatchMobileKit

/// Queue, Steer, Send and Stop as ChatKit draws and reports them. Every tap
/// is checked against the store as it is when handled: a stale or repeated
/// tap does nothing, and nothing the person staged is lost on the way.
@MainActor
final class LatchChatQueueTests: XCTestCase {
    private final class MemoryStorage: ConversationStoreStorage, @unchecked Sendable {
        func load(sessionID: String) throws -> ConversationStoreCache? { nil }
        func save(_ cache: ConversationStoreCache, sessionID: String) throws {}
    }

    /// Holds every upload until released, so the agent can change state
    /// while files are on their way.
    private actor GatedUploader: ConversationAttachmentUploading {
        private var gate: CheckedContinuation<Void, Never>?
        private var released = false

        func release() {
            released = true
            gate?.resume()
            gate = nil
        }

        func uploadAttachment(sessionID: String, name: String, data: Data) async throws -> AttachmentReceipt {
            if !released { await withCheckedContinuation { gate = $0 } }
            return AttachmentReceipt(path: "/work/\(name)", relativePath: name, name: name, bytes: data.count)
        }
    }

    private var dispatched: [String] = []

    private func state(
        phase: String = "working",
        canSend: Bool = true,
        withdraw: OperationAvailability? = OperationAvailability(enabled: true, reason: nil),
        turn: String? = "turn-1",
        pendingRequest: String? = nil,
        provider: String = "claude",
        timing: String? = nil
    ) -> ConversationState {
        var state = ConversationState(
            phase: phase,
            sendMessage: OperationAvailability(enabled: canSend, reason: canSend ? nil : "agent is working"),
            resolveRequest: OperationAvailability(enabled: false, reason: nil),
            pendingRequest: pendingRequest,
            connector: ConnectorIdentity(id: provider, version: "1")
        )
        state.withdrawMessage = withdraw
        state.hostQueueTiming = timing
        state.steerTurnId = phase == "working" ? turn : nil
        state.cancelTurn = OperationAvailability(enabled: phase == "working", reason: nil)
        return state
    }

    private func user(_ id: String, _ text: String, _ status: MessageStatus, ordinal: UInt64) -> ConversationItem {
        ConversationItem(id: id, ordinal: ordinal, createdAt: "now", kind: .message(role: "user", text: text, status: status))
    }

    private func store(
        _ items: [ConversationItem] = [], state: ConversationState, uploader: GatedUploader? = nil
    ) throws -> ConversationStore {
        let store = ConversationStore(
            sessionID: "ses",
            gateway: LatchGateway(link: try GatewayLink(address: "http://127.0.0.1:8787", token: "")),
            operationRetentionSeconds: 60,
            storage: MemoryStorage(),
            attachmentUploader: uploader
        )
        store.dispatchObserver = { [unowned self] message in
            switch message {
            case .sendMessage(_, let id, let text): dispatched.append("send:\(text):\(id)")
            case .steerMessage(_, _, let turn, let text, let item): dispatched.append("steer:\(turn):\(text):\(item ?? "-")")
            case .withdrawMessage(_, _, let item): dispatched.append("withdraw:\(item)")
            case .operationStatus(let id): dispatched.append("status:\(id)")
            default: dispatched.append("other")
            }
        }
        store.receive(.message(.snapshot(ConversationSnapshot(
            generation: "g", revision: 1, operationEpoch: "e", items: items,
            state: state, hasMoreBefore: false, reason: nil
        ))))
        store.receive(.state(.open))
        return store
    }

    private func change(_ store: ConversationStore, to state: ConversationState) {
        store.receive(.message(.stateChanged(generation: "g", revision: store.revision + 1, state: state)))
    }

    /// The texts of user messages the transcript draws.
    private func drawnUserTexts(_ snapshot: ChatSnapshot) -> [String] {
        snapshot.turns.compactMap(\.prompt).map(\.text)
    }

    private func composer(_ snapshot: ChatSnapshot) throws -> ChatComposerState {
        guard case .composer(let composer) = snapshot.footer else { throw CocoaError(.coderInvalidValue) }
        return composer
    }

    #if LATCH_CHATKIT_MESSAGE_ACTIONS
    func testUseAsDraftReusesTheExactPromptWithoutDispatching() throws {
        let prompt = "Earlier prompt\n"
        let store = try store([user("prompt", prompt, .observed, ordinal: 1)], state: state())
        let adapter = LatchChatAdapter(store: store)
        let reuse = ChatIntent.useAsDraft(messageID: "prompt", text: prompt)
        XCTAssertEqual(adapter.snapshot.messageActions.useAsDraft, .enabled)

        for (draft, expected) in [("", prompt), (" \n ", prompt), ("My draft", "My draft\n\n" + prompt)] {
            store.draft = draft
            XCTAssertEqual(adapter.perform(reuse), .performed)
            XCTAssertEqual(store.draft, expected)
        }
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testUseAsDraftRefusesInvalidTargetsAndLostWriteAccess() throws {
        let reply = ConversationItem(id: "reply", ordinal: 2, createdAt: "now",
                                     kind: .message(role: "assistant", text: "Earlier prompt", status: .observed))
        let command = "<bash-input>pwd</bash-input>"
        let store = try store([
            user("prompt", "Earlier prompt", .observed, ordinal: 1), reply,
            user("command", command, .observed, ordinal: 3),
            user("waiting", "Earlier prompt", .queued, ordinal: 4)
        ], state: state())
        let adapter = LatchChatAdapter(store: store)
        store.draft = "My draft"
        for (id, text) in [("missing", "Earlier prompt"), ("reply", "Earlier prompt"),
                           ("prompt", "Previous wording"), ("command", command), ("waiting", "Earlier prompt")] {
            XCTAssertEqual(adapter.perform(.useAsDraft(messageID: id, text: text)), .refused, id)
            XCTAssertEqual(store.draft, "My draft", id)
        }

        let reuse = ChatIntent.useAsDraft(messageID: "prompt", text: "Earlier prompt")
        let notice = ChatNotice(id: "read-only", kind: .unavailable, title: "Read only")
        let reader = LatchChatAdapter(store: store, host: LatchChatHost(readOnly: notice))
        XCTAssertEqual(reader.snapshot.messageActions.useAsDraft, .absent)
        XCTAssertEqual(reader.perform(reuse), .refused)
        store.isWritable = false
        XCTAssertEqual(adapter.snapshot.messageActions.useAsDraft, .absent)
        XCTAssertEqual(adapter.perform(reuse), .refused)
        XCTAssertEqual(store.draft, "My draft")
        XCTAssertEqual(store.waitingMessages.map(\.id), ["waiting"])
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testUseAsDraftRefusesCurrentDraftConflictsWithReasons() throws {
        let store = try store([user("prompt", "Earlier prompt", .observed, ordinal: 1)], state: state())
        let adapter = LatchChatAdapter(store: store)
        let reuse = ChatIntent.useAsDraft(messageID: "prompt", text: "Earlier prompt")
        store.draft = "My draft"
        var quote = LatchChatQuoteSlot()
        let passage = ChatQuote(conversationID: "ses", messageID: "reply", text: "Excerpt")

        func checkRefusal(_ reason: String, file: StaticString = #filePath, line: UInt = #line) {
            XCTAssertEqual(adapter.snapshot(quote: quote).messageActions.useAsDraft, .disabled(reason: reason),
                           file: file, line: line)
            XCTAssertEqual(adapter.perform(reuse, quote: &quote), .refused, file: file, line: line)
            XCTAssertEqual(store.draft, "My draft", file: file, line: line)
        }

        quote.stage(passage, in: adapter.quoteScope)
        checkRefusal("Send or remove the quote before editing.")
        XCTAssertEqual(quote.quote(in: adapter.quoteScope), passage)
        quote.clear()

        let file = ConversationAttachment(name: "log.txt", data: Data(count: 8), kind: .file)
        store.addAttachment(file, maximumBytes: nil)
        checkRefusal("Send or remove the staged files before editing.")
        store.attachmentPhase = .uploading
        checkRefusal("Wait for the current message to finish sending.")
        XCTAssertEqual(store.attachments.map(\.id), [file.id])
        store.attachmentPhase = .idle
        store.removeAttachment(file.id)

        change(store, to: state(pendingRequest: "req"))
        checkRefusal("Answer the request first.")
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testUseAsDraftWaitsForTextAlreadyReturningFromTheQueue() throws {
        let store = try store([user("prompt", "Earlier prompt", .observed, ordinal: 1),
                               user("waiting", "Queued text", .queued, ordinal: 2)], state: state())
        let adapter = LatchChatAdapter(store: store)
        store.draft = "My draft"
        XCTAssertEqual(adapter.perform(.editWaiting(messageID: "waiting")), .performed)
        XCTAssertEqual(adapter.snapshot.messageActions.useAsDraft,
                       .disabled(reason: "Wait for the queued message to return to your draft."))
        XCTAssertEqual(adapter.perform(.useAsDraft(messageID: "prompt", text: "Earlier prompt")), .refused)
        XCTAssertEqual(store.draft, "My draft")
        XCTAssertEqual(dispatched, ["withdraw:waiting"])
    }

    func testUseAsDraftWaitsForAnInFlightSend() throws {
        let store = try store([user("prompt", "Earlier prompt", .observed, ordinal: 1)], state: state(phase: "idle"))
        let adapter = LatchChatAdapter(store: store)
        store.draft = "Send this"
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "Send this"))), .performed)
        let operation = try XCTUnwrap(store.operations.first)
        let previousDispatches = dispatched
        store.draft = "New draft"
        XCTAssertEqual(adapter.snapshot.messageActions.useAsDraft,
                       .disabled(reason: "Wait for the current message to finish sending."))
        XCTAssertEqual(adapter.perform(.useAsDraft(messageID: "prompt", text: "Earlier prompt")), .refused)
        XCTAssertEqual(store.draft, "New draft")
        XCTAssertEqual(store.operations.map(\.id), [operation.id])
        XCTAssertEqual(dispatched, previousDispatches)
    }
    #endif

    // MARK: - Waiting rows

    func testAHostThatKeepsQueuedMessagesShowsThemWaitingWithoutControls() throws {
        let store = try store([user("said", "Earlier", .observed, ordinal: 1), user("q", "Run the tests next", .queued, ordinal: 2)],
                              state: state(withdraw: nil))
        let snapshot = LatchChatAdapter(store: store).snapshot
        XCTAssertEqual(snapshot.waiting.map(\.id), ["q"])
        XCTAssertEqual(snapshot.waiting.first?.edit, .absent)
        XCTAssertEqual(snapshot.waiting.first?.remove, .absent)
        XCTAssertEqual(snapshot.waiting.first?.steer, .absent)
        XCTAssertEqual(drawnUserTexts(snapshot), ["Earlier"], "waiting is not history")
        XCTAssertEqual(LatchChatAdapter(store: store).perform(.editWaiting(messageID: "q")), .refused)
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testAHeldRowExplainsWhyAndAnOfferedRowSteersOnlyTheTurnItWasDrawnFor() throws {
        let held = try store([user("q", "next", .queued, ordinal: 1)],
                             state: state(withdraw: OperationAvailability(enabled: false, reason: "bridge is reconnecting")))
        let row = try XCTUnwrap(LatchChatAdapter(store: held).snapshot.waiting.first)
        XCTAssertEqual(row.edit, .disabled(reason: "Bridge is reconnecting."))
        XCTAssertEqual(row.steer, .disabled(reason: "Bridge is reconnecting."))

        let store = try store([user("q", "next", .queued, ordinal: 1)], state: state())
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.snapshot.waiting.first?.steer, .enabled)
        XCTAssertEqual(adapter.perform(.steerWaiting(messageID: "q", turnID: "turn-0")), .refused)
        XCTAssertEqual(adapter.perform(.steerWaiting(messageID: "q", turnID: "turn-1")), .performed)
        XCTAssertEqual(adapter.perform(.steerWaiting(messageID: "q", turnID: "turn-1")), .refused, "one change at a time")
        XCTAssertEqual(dispatched, ["steer:turn-1:next:q"])
    }

    func testEachQueuedMessageIsDrawnOnceWhicheverOfReceiptAndRowComesFirst() throws {
        let store = try store(state: state())
        store.draft = "same"
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.perform(.queue(ChatOutgoingMessage(text: "same"))), .performed)
        XCTAssertEqual(adapter.perform(.queue(ChatOutgoingMessage(text: "same"))), .refused, "a second tap finds the draft gone")
        store.draft = "same"
        XCTAssertEqual(adapter.perform(.queue(ChatOutgoingMessage(text: "same"))), .performed, "typed again, it is new")
        let first = store.operations[0].id, second = store.operations[1].id

        func count() -> Int {
            let snapshot = adapter.snapshot
            return drawnUserTexts(snapshot).filter { $0 == "same" }.count + snapshot.waiting.filter { $0.text == "same" }.count
        }
        XCTAssertEqual(count(), 2)
        // Receipt first for one, row first for the other.
        store.receive(.message(.operationResult(operationId: first, status: "queued", itemId: "a", reason: nil)))
        XCTAssertEqual(count(), 2)
        store.receive(.message(.itemsUpserted(generation: "g", revision: 2, items: [user("b", "same", .queued, ordinal: 2)])))
        XCTAssertEqual(count(), 2)
        store.receive(.message(.itemsUpserted(generation: "g", revision: 3, items: [user("a", "same", .queued, ordinal: 1)])))
        XCTAssertEqual(count(), 2)
        store.receive(.message(.operationResult(operationId: second, status: "queued", itemId: "b", reason: nil)))
        XCTAssertEqual(adapter.snapshot.waiting.map(\.id), ["a", "b"])
        XCTAssertEqual(count(), 2)
        XCTAssertEqual(dispatched.filter { $0.hasPrefix("send:") }.count, 2)
    }

    // MARK: - Send, Queue, Stop

    func testLateActionsExplainRefusalWithoutDispatchingOrChangingStagedContent() throws {
        let store = try store(state: state(phase: "idle"))
        store.draft = "Keep this draft"
        store.addAttachment(ConversationAttachment(name: "report.txt", data: Data([1]), kind: .file, thumbnail: nil),
                            maximumBytes: nil)
        let adapter = LatchChatAdapter(store: store)
        let message = ChatOutgoingMessage(text: store.draft, fileIDs: store.attachments.map(\.id.uuidString))
        change(store, to: state(turn: "turn-2"))

        let checks: [(ChatIntent, String)] = [
            (.send(message), "Wait until the agent is ready to send these files."),
            (.steer(ChatOutgoingMessage(text: store.draft), turnID: "turn-1"), "The selected turn can no longer be steered."),
            (.cancelTurn(turnID: "turn-1"), "The selected turn can no longer be stopped.")
        ]
        for (intent, explanation) in checks {
            XCTAssertEqual(adapter.perform(intent), .refused)
            XCTAssertEqual(adapter.refusalExplanation(for: intent), explanation)
        }
        XCTAssertEqual(store.draft, "Keep this draft")
        XCTAssertEqual(store.attachments.map(\.name), ["report.txt"])
        XCTAssertTrue(store.queuedMessages.isEmpty)
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testSendThatWouldWaitSendsNothingAndKeepsTheDraft() throws {
        let store = try store(state: state(phase: "idle"))
        store.draft = "Run the tests"
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.submit.mode, .send)

        // Busy before the tap is handled: the host would queue it.
        change(store, to: state())
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "Run the tests"))), .refused)
        // Idle again, but the socket is reconnecting: the store would queue it here.
        change(store, to: state(phase: "idle"))
        store.receive(.state(.reconnecting(attempt: 1)))
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "Run the tests"))), .refused)
        XCTAssertEqual(store.draft, "Run the tests")
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertTrue(dispatched.isEmpty)

        store.receive(.state(.open))
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "Edited since"))), .refused, "not the draft")
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "Run the tests"))), .performed)
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "Run the tests"))), .refused, "a double tap sends once")
        XCTAssertEqual(store.draft, "")
        XCTAssertEqual(dispatched.count, 1)
    }

    func testSendWithFilesThatFinishUploadingAfterTheAgentGotBusySendsNothing() async throws {
        let uploader = GatedUploader()
        let store = try store(state: state(phase: "idle"), uploader: uploader)
        let file = ConversationAttachment(name: "log.txt", data: Data(count: 8), kind: .file)
        store.addAttachment(file, maximumBytes: nil)
        store.draft = "See the log"
        let adapter = LatchChatAdapter(store: store)
        let message = ChatOutgoingMessage(text: "See the log", fileIDs: [file.id.uuidString])
        XCTAssertEqual(adapter.perform(.send(message)), .performed)
        XCTAssertEqual(adapter.perform(.send(message)), .refused, "files are on their way")

        change(store, to: state())
        await uploader.release()
        await store.attachmentSendTask?.value
        XCTAssertTrue(dispatched.isEmpty)
        XCTAssertEqual(store.draft, "See the log")
        XCTAssertEqual(store.attachments.map(\.id), [file.id], "kept, with its receipt, for a fresh tap")
        XCTAssertEqual(store.attachmentPhase, .failed("Wait until the agent is ready to send these files."))

        // The host takes queued text while it works. Files require Send.
        let queued = ChatOutgoingMessage(text: "See the log", fileIDs: [file.id.uuidString])
        XCTAssertEqual(adapter.perform(.queue(queued)), .refused)
        XCTAssertEqual(store.attachments.map(\.id), [file.id])
        change(store, to: state(phase: "idle"))
        XCTAssertEqual(adapter.perform(.send(queued)), .performed)
        await store.attachmentSendTask?.value
        XCTAssertEqual(dispatched.count, 1)
        XCTAssertTrue(store.attachments.isEmpty)
    }

    func testQueueSendsAtOnceWhenTheAgentIsReadyButNeverAheadOfWhatWaits() throws {
        let store = try store(state: state(phase: "idle"))
        let adapter = LatchChatAdapter(store: store)
        store.draft = "first"
        XCTAssertEqual(adapter.perform(.queue(ChatOutgoingMessage(text: "first"))), .performed)
        XCTAssertEqual(dispatched.count, 1, "ready: one ordinary send")
        XCTAssertTrue(store.queuedMessages.isEmpty)

        change(store, to: state(canSend: false))
        store.draft = "second"
        XCTAssertEqual(adapter.perform(.queue(ChatOutgoingMessage(text: "second"))), .performed)
        store.draft = "third"
        XCTAssertEqual(adapter.perform(.queue(ChatOutgoingMessage(text: "third"))), .performed)
        XCTAssertEqual(store.queuedMessages.map(\.text), ["second", "third"])
        XCTAssertEqual(dispatched.count, 1)
        XCTAssertTrue(dispatched.allSatisfy { !$0.hasPrefix("steer") })
    }

    func testHostQueueRefusesADowngradeAndKeepsTheDraft() throws {
        let store = try store(state: state())
        let adapter = LatchChatAdapter(store: store)
        store.draft = "  Run the tests  "
        let snapshot = adapter.snapshot
        let drawnComposer = try composer(snapshot)
        let layout = ChatComposerLayout(draft: store.draft, composer: drawnComposer, turn: snapshot.turnControls)
        let intent = try XCTUnwrap(layout.submitIntent(for: ChatOutgoingMessage(text: store.draft)))
        XCTAssertEqual(layout.primaryAction, .queue(.host))
        var quote = LatchChatQuoteSlot()

        change(store, to: state(canSend: false))
        XCTAssertEqual(adapter.submit.mode, .queueOnDevice)
        XCTAssertEqual(adapter.perform(intent, quote: &quote, offeredSubmitMode: drawnComposer.submit.mode), .refused)
        XCTAssertEqual(store.draft, "  Run the tests  ")
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertTrue(dispatched.isEmpty)

        change(store, to: state(phase: "idle"))
        store.receive(.state(.reconnecting(attempt: 1)))
        XCTAssertEqual(adapter.perform(intent, quote: &quote, offeredSubmitMode: drawnComposer.submit.mode), .refused)
        XCTAssertEqual(store.draft, "  Run the tests  ")
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertTrue(dispatched.isEmpty)

        store.receive(.state(.open))
        XCTAssertEqual(adapter.perform(intent, quote: &quote, offeredSubmitMode: drawnComposer.submit.mode), .performed)
        XCTAssertEqual(store.draft, "")
        XCTAssertTrue(store.queuedMessages.isEmpty)
        XCTAssertEqual(dispatched.map { $0.hasPrefix("send:Run the tests:") }, [true])
    }

    func testHostQueueDoesNotJoinAnExistingDeviceBacklog() throws {
        let store = try store(state: state(canSend: false))
        store.send(text: "first")
        store.send(text: "second")
        change(store, to: state())
        XCTAssertEqual(store.queuedMessages.map(\.text), ["first", "second"])
        XCTAssertTrue(dispatched.isEmpty)

        let adapter = LatchChatAdapter(store: store)
        store.draft = "third"
        var quote = LatchChatQuoteSlot()
        let intent = ChatIntent.queue(ChatOutgoingMessage(text: store.draft))
        XCTAssertEqual(adapter.perform(intent, quote: &quote, offeredSubmitMode: .queueOnHost), .refused)
        XCTAssertEqual(store.draft, "third")
        XCTAssertEqual(store.queuedMessages.map(\.text), ["first", "second"])
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testQueueOfferUsesKnownTimingAndRejectsAnUnknownReplacement() throws {
        let store = try store(state: state(provider: "codex", timing: "afterTurn"))
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.submit.mode, .queueOnHost)
        XCTAssertFalse(adapter.submit.files.isEnabled)
        store.draft = "hold this"
        let intent = ChatIntent.queue(ChatOutgoingMessage(text: store.draft))
        var quote = LatchChatQuoteSlot()
        change(store, to: state(provider: "codex", timing: "futureTiming"))
        XCTAssertEqual(adapter.submit.mode, .queueOnDevice)
        XCTAssertEqual(adapter.perform(intent, quote: &quote, offeredSubmitMode: .queueOnHost), .refused)
        XCTAssertEqual(store.draft, "hold this")
        XCTAssertTrue(dispatched.isEmpty)

        change(store, to: state(provider: "codex", timing: "nextEligibleBatch"))
        let composer = try composer(adapter.snapshot)
        XCTAssertEqual(composer.submit.mode, .queueOnHost)
        XCTAssertEqual(composer.notices.first?.id, "queue-timing")
        change(store, to: state(provider: "codex"))
        XCTAssertEqual(adapter.submit.mode, .queueOnDevice)
        change(store, to: state())
        XCTAssertEqual(adapter.submit.mode, .queueOnHost, "verified legacy Claude fallback")
    }

    func testQueueTimingNoticeNamesHostAndTimingAndNeverSaysSteerStops() throws {
        let store = try store(state: state(provider: "codex", timing: "afterTurn"))
        let adapter = LatchChatAdapter(store: store)
        let after = try composer(adapter.snapshot).notices.first
        XCTAssertEqual(after?.title, "On Mac · After this turn")
        change(store, to: state(provider: "codex", timing: "nextEligibleBatch"))
        let batch = try composer(adapter.snapshot).notices.first
        XCTAssertEqual(batch?.title, "On Mac · After the next eligible tool batch")
        if let detail = batch?.detail { XCTAssertTrue(detail.contains("without stopping")) }
        change(store, to: state(provider: "codex"))
        XCTAssertTrue(try composer(adapter.snapshot).notices.isEmpty, "device queue claims no host timing")
    }

    func testStopReachesOnlyTheTurnItWasDrawnForAndLeavesDraftAndQueueAlone() throws {
        let store = try store([user("q", "next", .queued, ordinal: 1)], state: state())
        store.draft = "half"
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.perform(.cancelTurn(turnID: "turn-0")), .refused)
        XCTAssertEqual(adapter.perform(.cancelTurn(turnID: nil)), .refused, "a turn is named now")
        XCTAssertEqual(adapter.perform(.cancelTurn(turnID: "turn-1")), .performed)
        XCTAssertEqual(adapter.perform(.cancelTurn(turnID: "turn-1")), .refused, "already stopping")
        XCTAssertEqual(store.draft, "half")
        XCTAssertEqual(store.waitingMessages.map(\.id), ["q"])
    }

    // MARK: - Steer

    func testSteerIsHeldWithAReasonAndRefusedForAnyOtherTurn() throws {
        let store = try store(state: state(canSend: false))
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.snapshot.turnControls.steer, .enabled)
        store.draft = "Use staging"
        XCTAssertEqual(adapter.perform(.steer(ChatOutgoingMessage(text: "Use staging"), turnID: "turn-0")), .refused)
        XCTAssertEqual(adapter.perform(.steer(ChatOutgoingMessage(text: "Use staging"), turnID: "turn-1")), .performed)
        XCTAssertEqual(store.draft, "")
        XCTAssertEqual(adapter.snapshot.turnControls.steer, .disabled(reason: "Wait for the last message to arrive."))
        store.draft = "Use staging"
        XCTAssertEqual(adapter.perform(.steer(ChatOutgoingMessage(text: "Use staging"), turnID: "turn-1")), .refused)
        XCTAssertEqual(dispatched, ["steer:turn-1:Use staging:-"])

        change(store, to: state(phase: "idle"))
        XCTAssertEqual(adapter.snapshot.turnControls.steer, .absent, "no turn to steer")
    }

    // MARK: - Edit keeps what the person staged

    func testEditIsRefusedWhileAQuoteOrFilesAreStagedAndTakesNothingAway() throws {
        let reply = ConversationItem(id: "a1", ordinal: 1, createdAt: "now",
                                     kind: .message(role: "assistant", text: "Done", status: .complete))
        let store = try store([reply, user("q", "next", .queued, ordinal: 2)], state: state())
        let adapter = LatchChatAdapter(store: store)
        var slot = LatchChatQuoteSlot()
        let quote = ChatQuote(conversationID: "ses", messageID: "a1", text: "Done")
        slot.stage(quote, in: adapter.quoteScope)
        store.draft = "About this"

        XCTAssertEqual(adapter.perform(.editWaiting(messageID: "q"), quote: &slot), .refused)
        XCTAssertEqual(slot.quote(in: adapter.quoteScope), quote)
        XCTAssertEqual(store.draft, "About this")
        slot.clear()

        let file = ConversationAttachment(name: "a.txt", data: Data(count: 4), kind: .file)
        store.addAttachment(file, maximumBytes: nil)
        XCTAssertEqual(adapter.perform(.editWaiting(messageID: "q"), quote: &slot), .refused)
        store.removeAttachment(file.id)
        XCTAssertTrue(dispatched.isEmpty)

        XCTAssertEqual(adapter.perform(.editWaiting(messageID: "q"), quote: &slot), .performed)
        XCTAssertEqual(store.draft, "About this", "nothing until the host gives it back")
        guard case .disabled = adapter.quoting.control else { return XCTFail("no quote while the text is on its way back") }
        XCTAssertEqual(dispatched, ["withdraw:q"])
    }

    func testReturnedTextThatFindsFilesStagedWaitsAsARowUntilTheDraftCanTakeIt() throws {
        let store = try store([user("q", "next", .queued, ordinal: 1)], state: state())
        store.draft = "mine"
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.perform(.editWaiting(messageID: "q")), .performed)
        let edit = try XCTUnwrap(store.queueChange)
        let file = ConversationAttachment(name: "a.txt", data: Data(count: 4), kind: .file)
        store.addAttachment(file, maximumBytes: nil)
        store.receive(.message(.operationResult(operationId: edit.id, status: "accepted", itemId: nil, reason: nil)))

        let row = try XCTUnwrap(adapter.snapshot.operations.first)
        XCTAssertEqual(row.text, "next")
        XCTAssertEqual(row.actions, [.edit, .dismiss])
        XCTAssertTrue(adapter.snapshot.waiting.isEmpty, "one representation: the returned row")
        XCTAssertEqual(adapter.perform(.resolveOperation(id: row.id, action: .edit)), .refused)
        XCTAssertEqual(store.draft, "mine")

        store.removeAttachment(file.id)
        XCTAssertEqual(adapter.perform(.resolveOperation(id: row.id, action: .edit)), .performed)
        XCTAssertEqual(store.draft, "mine\n\nnext")
        XCTAssertTrue(adapter.snapshot.operations.isEmpty)
        XCTAssertEqual(dispatched, ["withdraw:q"], "returned text is never sent by itself")
    }

    func testReadOnlyRefusesEveryQueueChangeAndHidesReturnedText() throws {
        let store = try store([user("q", "next", .queued, ordinal: 1)], state: state())
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.perform(.editWaiting(messageID: "q")), .performed)
        store.receive(.message(.operationResult(operationId: try XCTUnwrap(store.queueChange).id,
                                                status: "refused", itemId: nil, reason: "Already delivered.")))
        let reader = LatchChatAdapter(store: store, host: LatchChatHost(
            readOnly: ChatNotice(id: "read-only", kind: .readOnly, title: "Read only")
        ))
        let row = try XCTUnwrap(reader.snapshot.waiting.first)
        XCTAssertEqual([row.edit, row.remove, row.steer], [.absent, .absent, .absent])
        XCTAssertEqual(row.failure, "Already delivered.")
        for intent: ChatIntent in [.editWaiting(messageID: "q"), .removeWaiting(messageID: "q"),
                                   .steerWaiting(messageID: "q", turnID: "turn-1"), .cancelTurn(turnID: "turn-1")] {
            XCTAssertEqual(reader.perform(intent), .refused)
        }
        XCTAssertEqual(dispatched, ["withdraw:q"])
    }

    func testRowsCarryWhereTheyWaitAndWhatIsBeingDoneAndSteersAreStatusOnly() throws {
        let store = try store([user("q", "next", .queued, ordinal: 1)], state: state(canSend: false))
        store.send(text: "on the phone")
        let adapter = LatchChatAdapter(store: store)
        XCTAssertEqual(adapter.snapshot.waiting.map(\.location), [.host, .device])
        XCTAssertEqual(adapter.snapshot.waitingSummary.location, nil, "mixed")

        XCTAssertEqual(adapter.perform(.removeWaiting(messageID: "q")), .performed)
        XCTAssertEqual(adapter.snapshot.waiting.map(\.activity), [.removing, .waiting])
        XCTAssertEqual(adapter.snapshot.waitingSummary.count, 2, "counted once while it changes")
        store.receive(.message(.operationResult(operationId: try XCTUnwrap(store.queueChange).id,
                                                status: "accepted", itemId: nil, reason: nil)))

        store.draft = "Use staging"
        XCTAssertEqual(adapter.perform(.steer(ChatOutgoingMessage(text: "Use staging"), turnID: "turn-1")), .performed)
        let snapshot = adapter.snapshot
        XCTAssertEqual(snapshot.pendingSteers.count, 1)
        XCTAssertEqual(snapshot.waitingSummary.count, 1, "a draft steer is not queued")
        XCTAssertFalse(drawnUserTexts(snapshot).contains("Use staging"), "not history until the turn shows it")
        store.receive(.state(.reconnecting(attempt: 1)))
        XCTAssertEqual(adapter.snapshot.pendingSteers.first?.status, .checking)
    }
}
