import XCTest

@testable import LatchMobileKit

/// What waits, and what each tap on it may dispatch. Every logical message
/// has one representation whatever order the host's receipt and row arrive
/// in; seeing a message wait is separate from being able to change it; and a
/// reconnect asks about what it does not know rather than sending it again.
@MainActor
final class ConversationQueueReconciliationTests: XCTestCase {
    private final class MemoryStorage: ConversationStoreStorage, @unchecked Sendable {
        func load(sessionID: String) throws -> ConversationStoreCache? { nil }
        func save(_ cache: ConversationStoreCache, sessionID: String) throws {}
    }

    /// One line per dispatched client message: kind and operation id.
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
            resolveRequest: OperationAvailability(enabled: pendingRequest != nil, reason: nil),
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

    private func store(_ items: [ConversationItem] = [], state: ConversationState) throws -> ConversationStore {
        let store = ConversationStore(
            sessionID: "ses_queue",
            gateway: LatchGateway(link: try GatewayLink(address: "http://127.0.0.1:8787", token: "")),
            operationRetentionSeconds: 60,
            storage: MemoryStorage()
        )
        store.dispatchObserver = { [unowned self] message in
            switch message {
            case .sendMessage(_, let id, _): dispatched.append("send:\(id)")
            case .steerMessage(_, let id, _, _, let item): dispatched.append("steer:\(id):\(item ?? "-")")
            case .withdrawMessage(_, let id, let item): dispatched.append("withdraw:\(id):\(item)")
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

    private func upsert(_ store: ConversationStore, _ items: [ConversationItem]) {
        store.receive(.message(.itemsUpserted(generation: "g", revision: store.revision + 1, items: items)))
    }

    private func result(_ store: ConversationStore, _ id: String, _ status: String, item: String? = nil, reason: String? = nil) {
        store.receive(.message(.operationResult(operationId: id, status: status, itemId: item, reason: reason)))
    }

    /// Every place a message can be drawn: waiting rows, and transcript rows
    /// the transcript does not leave out.
    private func representations(of text: String, in store: ConversationStore) -> Int {
        let hidden = store.waitingItemIDs
        let rows = store.retainedItems.filter { item in
            guard !hidden.contains(item.id), case .message("user", let body, _) = item.kind else { return false }
            return body == text
        }
        return rows.count + store.waitingMessages.filter { $0.text == text }.count
    }

    // MARK: - One representation, whatever arrives first

    func testAReceiptBeforeItsRowShowsTheMessageWaitingOnceOnTheHost() throws {
        let store = try store(state: state())
        store.send(text: "Run the tests next")
        let operation = try XCTUnwrap(store.operations.first)
        XCTAssertEqual(representations(of: "Run the tests next", in: store), 1, "sending: the optimistic row only")

        result(store, operation.id, "queued", item: "hub-1")
        XCTAssertEqual(store.waitingMessages.map(\.id), ["hub-1"])
        XCTAssertEqual(store.waitingMessages.first?.isOnHost, true)
        XCTAssertEqual(store.waitingMessages.first?.canChange, false, "nothing to withdraw until the host lists it")
        XCTAssertEqual(store.waitingMessages.first?.holdReason, "Waiting for the host to list this message.")
        XCTAssertTrue(store.waitingItemIDs.contains(operation.optimisticItemID))
        XCTAssertEqual(representations(of: "Run the tests next", in: store), 1)

        upsert(store, [user("hub-1", "Run the tests next", .queued, ordinal: 1)])
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertEqual(store.waitingMessages.map(\.id), ["hub-1"])
        XCTAssertEqual(store.waitingMessages.first?.canChange, true)
        XCTAssertEqual(representations(of: "Run the tests next", in: store), 1)
        XCTAssertEqual(dispatched, ["send:\(operation.id)"])
    }

    func testARowBeforeItsReceiptIsHeldBackUntilTheReceiptNamesIt() throws {
        let store = try store([user("earlier", "Earlier", .queued, ordinal: 1)], state: state())
        store.send(text: "Summarize failures")
        let operation = try XCTUnwrap(store.operations.first)

        upsert(store, [user("hub-2", "Summarize failures", .queued, ordinal: 2)])
        XCTAssertEqual(store.waitingMessages.map(\.id), ["earlier"], "a row that was already waiting stays")
        XCTAssertTrue(store.waitingItemIDs.contains("hub-2"), "nor is it drawn as history")
        XCTAssertEqual(representations(of: "Summarize failures", in: store), 1)

        result(store, operation.id, "queued", item: "hub-2")
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertEqual(store.waitingMessages.map(\.id), ["earlier", "hub-2"])
        XCTAssertEqual(representations(of: "Summarize failures", in: store), 1)
    }

    func testIdenticalTextsKeepTheirOwnIdentities() throws {
        let store = try store(state: state())
        store.send(text: "same")
        store.send(text: "same")
        let first = store.operations[0], second = store.operations[1]
        result(store, first.id, "queued", item: "hub-a")
        // The first is delivered; the second's receipt is still on its way.
        upsert(store, [user("hub-a", "same", .observed, ordinal: 1)])
        XCTAssertEqual(store.operations.map(\.id), [second.id], "one delivered row settles one send, not both")

        result(store, second.id, "queued", item: "hub-b")
        upsert(store, [user("hub-b", "same", .queued, ordinal: 2)])
        XCTAssertEqual(store.waitingMessages.map(\.id), ["hub-b"])
        XCTAssertEqual(representations(of: "same", in: store), 2, "one delivered, one waiting")
        XCTAssertEqual(dispatched, ["send:\(first.id)", "send:\(second.id)"])
    }

    func testOwnedQueueFollowsItsCanonicalRowEvenWhenEqualTerminalTextArrivesFirst() throws {
        for provider in ["codex", "claude"] {
            let store = try store(state: state(provider: provider, timing: "afterTurn"))
            XCTAssertTrue(store.queueOnHost(text: "same"))
            let operation = try XCTUnwrap(store.operations.first)
            let id = operation.canonicalQueueItemID
            upsert(store, [user("native", "same", .observed, ordinal: 1)])
            XCTAssertEqual(store.operations.map(\.id), [operation.id])

            var row = user(id, "same", .queued, ordinal: 2)
            row.queueDelivery = QueueDelivery(phase: "held", reason: nil)
            upsert(store, [row])
            XCTAssertTrue(store.operations.isEmpty, "canonical row arrived before receipt")
            XCTAssertEqual(representations(of: "same", in: store), 2)
            result(store, operation.id, "queued", item: id)
            XCTAssertEqual(store.waitingMessages.map(\.id), [id])

            row = user(id, "same", .submitted, ordinal: 2)
            row.queueDelivery = QueueDelivery(phase: "handoffPending", reason: nil)
            upsert(store, [row])
            XCTAssertEqual(store.waitingMessages.first?.activity, .handingOff)
            XCTAssertFalse(store.steerQueuedMessage(id, expectedTurnID: "turn-1"))
            store.editQueuedMessage(id)
            store.removeQueuedMessage(id)
            XCTAssertTrue(store.draft.isEmpty)
            XCTAssertNil(store.queueChange)

            row.queueDelivery = QueueDelivery(phase: "uncertain", reason: nil)
            upsert(store, [row])
            XCTAssertEqual(store.waitingMessages.first?.activity, .checking)
            XCTAssertEqual(representations(of: "same", in: store), 2)

            row = user(id, "same", .observed, ordinal: 3)
            row.queueDelivery = QueueDelivery(phase: "delivered", reason: nil)
            upsert(store, [row])
            XCTAssertTrue(store.waitingMessages.isEmpty)
            XCTAssertEqual(representations(of: "same", in: store), 2)
        }
    }

    func testOwnedSendReconnectQueriesReceiptAndCanonicalRefusalRecoversOnce() throws {
        let store = try store(state: state(provider: "codex", timing: "afterTurn"))
        store.send(text: "follow-up")
        let operation = try XCTUnwrap(store.operations.first)
        store.receive(.state(.reconnecting(attempt: 1)))
        store.receive(.state(.open))
        XCTAssertEqual(dispatched, ["send:\(operation.id)", "status:\(operation.id)"])
        result(store, operation.id, "ambiguous")

        let id = operation.canonicalQueueItemID
        var row = user(id, "follow-up", .failed, ordinal: 1)
        row.queueDelivery = QueueDelivery(phase: "refused", reason: "The private session ended.")
        upsert(store, [row])
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertEqual(store.hostQueueRefusals.map(\.id), [id])
        XCTAssertTrue(store.waitingItemIDs.contains(id))
        store.draft = "already typed"
        XCTAssertTrue(store.resolveHostQueueRefusal(id, edit: true))
        XCTAssertFalse(store.resolveHostQueueRefusal(id, edit: true))
        XCTAssertEqual(store.draft, "already typed\n\nfollow-up")
        XCTAssertTrue(store.hostQueueRefusals.isEmpty)
        XCTAssertEqual(dispatched.count, 2)
    }

    func testDeviceQueueRemainsOnPhoneWhenHostQueueAppearsDuringWork() throws {
        let store = try store(state: state(canSend: false, provider: "codex"))
        XCTAssertTrue(store.queueOnDevice(text: "queued here"))
        store.receive(.message(.stateChanged(
            generation: "g", revision: store.revision + 1, state: state(provider: "codex", timing: "afterTurn")
        )))
        XCTAssertEqual(store.waitingMessages.map(\.isOnHost), [false])
        XCTAssertTrue(dispatched.isEmpty)
        store.receive(.message(.stateChanged(
            generation: "g", revision: store.revision + 1, state: state(phase: "idle", provider: "codex", timing: "afterTurn")
        )))
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertEqual(dispatched.count, 1)
    }

    func testReopenedSocketWaitsForAuthoritativeHostRowsBeforeFlushingDeviceQueue() throws {
        let idle = state(phase: "idle", provider: "codex", timing: "afterTurn")
        let store = try store(state: idle)
        let socketID = UUID()
        store.socketID = socketID
        store.receive(.state(.reconnecting(attempt: 1)), from: socketID)
        XCTAssertTrue(store.queueOnDevice(text: "on this phone"))
        store.receive(.state(.reconnecting(attempt: 2)), from: socketID)
        store.receive(.state(.open), from: socketID)
        XCTAssertFalse(store.canSendNow)
        XCTAssertTrue(dispatched.isEmpty)

        var host = user("host", "older", .submitted, ordinal: 1)
        host.queueDelivery = QueueDelivery(phase: "handoffPending", reason: nil)
        let snapshot = ConversationSnapshot(
            generation: "g", revision: 2, operationEpoch: "e", items: [host],
            state: idle, hasMoreBefore: false, reason: nil
        )
        store.receive(.message(.snapshot(snapshot)), from: UUID())
        XCTAssertTrue(store.awaitingQueueSnapshot, "a superseded socket cannot confirm the baseline")
        store.receive(.message(.snapshot(snapshot)), from: socketID)
        XCTAssertEqual(store.waitingMessages.map(\.text), ["older", "on this phone"])
        XCTAssertTrue(dispatched.isEmpty)

        host.queueDelivery = QueueDelivery(phase: "delivered", reason: nil)
        upsert(store, [host])
        XCTAssertEqual(dispatched.count, 1)
        XCTAssertTrue(store.waitingMessages.isEmpty)
    }

    func testHandoffWinsAgainstAnEditWithoutChangingTheDraft() throws {
        let running = state(provider: "claude", timing: "afterTurn")
        var row = user("one", "host text", .queued, ordinal: 1)
        row.queueDelivery = QueueDelivery(phase: "held", reason: nil)
        let store = try store([row], state: running)
        store.draft = "keep my draft"
        store.editQueuedMessage(row.id)
        let edit = try XCTUnwrap(store.queueChange)
        row.queueDelivery = QueueDelivery(phase: "handoffPending", reason: nil)
        upsert(store, [row])
        result(store, edit.id, "refused", reason: "Handoff already started.")
        XCTAssertEqual(store.draft, "keep my draft")
        XCTAssertEqual(store.waitingMessages.map(\.activity), [.handingOff])
        XCTAssertFalse(store.waitingMessages.first?.canChange ?? true)
        XCTAssertEqual(dispatched, ["withdraw:\(edit.id):one"])
    }

    // MARK: - Seeing and changing are separate

    func testRowsTheHostKeepsAreShownWithoutControlsOrWithTheHostsReason() throws {
        let item = user("hub-1", "kept", .queued, ordinal: 1)
        let unsupported = try store([item], state: state(withdraw: nil))
        XCTAssertEqual(unsupported.waitingMessages.map(\.id), ["hub-1"])
        XCTAssertEqual(unsupported.waitingMessages.first?.canChange, false)
        XCTAssertNil(unsupported.waitingMessages.first?.holdReason)
        unsupported.editQueuedMessage("hub-1")
        unsupported.removeQueuedMessage("hub-1")
        unsupported.steerQueuedMessage("hub-1", expectedTurnID: "turn-1")
        XCTAssertNil(unsupported.queueChange)

        let held = try store([item], state: state(withdraw: OperationAvailability(enabled: false, reason: "bridge is reconnecting")))
        XCTAssertEqual(held.waitingMessages.first?.holdReason, "Bridge is reconnecting.")
        XCTAssertTrue(dispatched.isEmpty)
    }

    // MARK: - Changes in progress

    func testAWithdrawalIsShownInPlaceCheckedAfterReconnectAndNeverOfferedTwice() throws {
        let store = try store([user("one", "one", .queued, ordinal: 1), user("two", "two", .queued, ordinal: 2)], state: state())
        store.draft = "Include the logs"
        store.editQueuedMessage("two")
        let edit = try XCTUnwrap(store.queueChange)
        XCTAssertEqual(store.waitingMessages.map(\.activity), [.waiting, .withdrawing])
        XCTAssertEqual(store.waitingMessages.map(\.canChange), [false, false], "one change at a time")
        XCTAssertTrue(store.isReturningText)

        store.receive(.state(.reconnecting(attempt: 1)))
        XCTAssertEqual(store.waitingMessages.last?.activity, .checking)
        store.receive(.state(.open))
        XCTAssertEqual(store.waitingMessages.last?.activity, .checking)
        XCTAssertEqual(dispatched, ["withdraw:\(edit.id):two", "status:\(edit.id)"], "asked about, not withdrawn again")

        result(store, edit.id, "accepted")
        XCTAssertEqual(store.draft, "Include the logs\n\ntwo", "appended after a blank line, nothing typed lost")
        XCTAssertEqual(store.waitingMessages.map(\.id), ["one"], "gone before the host's removal arrives")
        store.receive(.message(.itemsRemoved(generation: "g", revision: store.revision + 1, itemIds: ["two"])))
        XCTAssertEqual(store.waitingMessages.map(\.id), ["one"])
        XCTAssertEqual(store.waitingMessages.first?.canChange, true)
    }

    func testARefusedWithdrawalLeavesTheDraftAndShowsWhy() throws {
        let store = try store([user("one", "one", .queued, ordinal: 1)], state: state())
        store.draft = "mine"
        store.editQueuedMessage("one")
        result(store, try XCTUnwrap(store.queueChange).id, "refused", reason: "Already delivered.")
        XCTAssertEqual(store.draft, "mine")
        XCTAssertEqual(store.waitingMessages.first?.failure, "Already delivered.")
        XCTAssertEqual(store.waitingMessages.first?.activity, .waiting)
        XCTAssertTrue(store.returnedTexts.isEmpty)
    }

    func testTextThatComesBackWhileFilesAreStagedWaitsForTheDraft() throws {
        let store = try store([user("one", "one", .queued, ordinal: 1)], state: state())
        store.draft = "mine"
        store.editQueuedMessage("one")
        let edit = try XCTUnwrap(store.queueChange)
        let file = ConversationAttachment(name: "a.txt", data: Data(count: 4), kind: .file)
        store.addAttachment(file, maximumBytes: nil)

        result(store, edit.id, "accepted")
        XCTAssertEqual(store.draft, "mine")
        XCTAssertEqual(store.returnedTexts, [ConversationReturnedText(id: edit.id, text: "one")])
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertFalse(store.adoptReturnedText(edit.id), "files still staged")
        XCTAssertEqual(store.attachments.map(\.id), [file.id])

        store.removeAttachment(file.id)
        XCTAssertTrue(store.adoptReturnedText(edit.id))
        XCTAssertEqual(store.draft, "mine\n\none")
        XCTAssertTrue(store.returnedTexts.isEmpty)
        XCTAssertFalse(store.adoptReturnedText(edit.id), "once")
    }

    func testARowSteerStaysInPlaceUntilTheTurnTakesIt() throws {
        let store = try store([user("one", "one", .queued, ordinal: 1)], state: state())
        store.steerQueuedMessage("one", expectedTurnID: "turn-0")
        XCTAssertTrue(dispatched.isEmpty, "a stale turn redirects nothing")
        store.steerQueuedMessage("one", expectedTurnID: "turn-1")
        let steer = try XCTUnwrap(store.queueChange)
        XCTAssertEqual(store.waitingMessages.map(\.activity), [.steering])
        result(store, steer.id, "accepted")
        XCTAssertEqual(store.waitingMessages.map(\.activity), [.steering], "counted once until it leaves")
        XCTAssertEqual(store.waitingMessages.first?.canChange, false)
        upsert(store, [user("one", "one", .submitted, ordinal: 1)])
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertEqual(dispatched, ["steer:\(steer.id):one"])
    }

    // MARK: - Draft steers

    func testADraftSteerIsPendingNotWaitingUntilTheTurnShowsIt() throws {
        let store = try store(state: state(canSend: false))
        store.draft = "Use the staging database"
        store.steerDraft(expectedTurnID: "turn-1")
        let steer = try XCTUnwrap(store.operations.first)
        XCTAssertEqual(store.pendingSteers, [ConversationPendingSteer(id: steer.id)])
        XCTAssertTrue(store.waitingMessages.isEmpty)
        XCTAssertEqual(store.steerHoldReason, "Wait for the last message to arrive.")
        XCTAssertNil(store.steerableTurnID)

        store.receive(.state(.reconnecting(attempt: 1)))
        XCTAssertEqual(store.pendingSteers.first?.isChecking, true)
        store.receive(.state(.open))
        XCTAssertEqual(dispatched, ["steer:\(steer.id):-", "steer:\(steer.id):-"], "the same operation, never a new one")

        result(store, steer.id, "accepted", item: "hub-s")
        XCTAssertEqual(store.pendingSteers.map(\.id), [steer.id], "not history until the transcript shows it")
        upsert(store, [user("hub-s", "Use the staging database", .submitted, ordinal: 1)])
        XCTAssertTrue(store.pendingSteers.isEmpty)
        XCTAssertEqual(store.steerableTurnID, "turn-1")
    }

    // MARK: - Send never waits

    func testSendNowRefusesWhatWouldWait() throws {
        let store = try store(state: state())
        XCTAssertFalse(store.sendNow(text: "now"), "working: it would wait on the host")
        XCTAssertEqual(store.sendNowBlockedReason, "Agent got busy. Queue instead.")

        store.receive(.message(.stateChanged(generation: "g", revision: store.revision + 1, state: state(phase: "idle"))))
        store.receive(.state(.reconnecting(attempt: 1)))
        store.send(text: "waits here")
        XCTAssertEqual(store.queuedMessages.map(\.text), ["waits here"])
        store.receive(.state(.open))
        // The head went out on reopening; the next must not jump ahead of it.
        XCTAssertTrue(store.queuedMessages.isEmpty)
        XCTAssertTrue(store.sendNow(text: "now"))
        XCTAssertEqual(dispatched.count, 2)
        XCTAssertTrue(dispatched.allSatisfy { $0.hasPrefix("send:") })
    }

    // MARK: - Reconnect and access

    func testReconnectAsksAboutWhatItCannotKnowAndSendsNothingNew() throws {
        let store = try store(state: state(canSend: false))
        store.send(text: "device one")
        store.send(text: "device two")
        XCTAssertEqual(store.queuedMessages.count, 2)
        store.receive(.message(.stateChanged(generation: "g", revision: store.revision + 1, state: state(phase: "idle"))))
        let head = try XCTUnwrap(store.operations.first)
        XCTAssertEqual(store.queuedMessages.map(\.text), ["device two"], "one head at a time")
        result(store, head.id, "ambiguous")
        // An uncertain head is the person's to review; the queue behind it
        // moves on, one at a time.
        let next = try XCTUnwrap(store.operations.last)
        XCTAssertEqual(next.text, "device two")
        XCTAssertTrue(store.queuedMessages.isEmpty)
        let known = Set(store.operations.map(\.id))
        dispatched = []

        store.receive(.state(.reconnecting(attempt: 1)))
        store.receive(.state(.open))
        XCTAssertEqual(dispatched.sorted(), ["send:\(next.id)", "status:\(head.id)"].sorted(),
                       "the unconfirmed send by its own id, a question about the ambiguous one, nothing new")
        XCTAssertEqual(Set(store.operations.map(\.id)), known)
        XCTAssertEqual(store.operations.first?.status, .ambiguous)
    }

    func testLosingWriteAccessStopsEveryDispatchAndCanForgetUnsentContent() throws {
        let store = try store([user("one", "one", .queued, ordinal: 1)], state: state(canSend: false))
        store.send(text: "on this phone")
        store.draft = "draft"
        store.isWritable = false
        store.receive(.message(.stateChanged(generation: "g", revision: store.revision + 1, state: state(phase: "idle"))))
        XCTAssertEqual(store.queuedMessages.map(\.text), ["on this phone"], "no device flush without access")
        XCTAssertEqual(store.waitingMessages.map(\.canChange), [false, false])
        store.send(text: "more")
        store.editQueuedMessage("one")
        XCTAssertFalse(store.sendNow(text: "now"))
        XCTAssertFalse(store.canCancelTurn)
        XCTAssertTrue(dispatched.isEmpty)

        store.discardUnsentContent()
        XCTAssertEqual(store.draft, "")
        XCTAssertTrue(store.queuedMessages.isEmpty && store.returnedTexts.isEmpty)
        XCTAssertEqual(store.waitingMessages.map(\.id), ["one"], "the host's own record stays readable")
    }

    func testBusyApprovalAndTransportHoldsKeepEligibleDeviceQueueText() throws {
        let store = try store(state: state(provider: "codex"))
        XCTAssertTrue(store.queueOnDevice(text: "Follow up when ready"))
        XCTAssertEqual(store.queuedMessages.map(\.text), ["Follow up when ready"])
        store.receive(.message(.stateChanged(
            generation: "g", revision: 2, state: state(phase: "idle", pendingRequest: "approval", provider: "codex")
        )))
        XCTAssertEqual(store.queuedMessages.map(\.text), ["Follow up when ready"])
        store.receive(.state(.reconnecting(attempt: 1)))
        let ready = state(phase: "idle", provider: "codex")
        store.receive(.message(.stateChanged(generation: "g", revision: 3, state: ready)))
        XCTAssertEqual(store.queuedMessages.map(\.text), ["Follow up when ready"])
        XCTAssertTrue(dispatched.isEmpty)
        store.receive(.state(.open))
        XCTAssertTrue(store.queuedMessages.isEmpty)
        XCTAssertEqual(store.operations.map(\.text), ["Follow up when ready"])
        XCTAssertEqual(dispatched.count, 1)
    }
}
