import Foundation

// MARK: - Sending

extension ConversationStore {
    public var canSend: Bool { state?.sendMessage.enabled == true && operationEpoch != nil }

    /// The agent's own reason for closing its newest turn, while no turn is
    /// open: `answer`, `aborted`, `refusal`, or `error`. Nil when unknown.
    public var turnOutcome: String? { state?.turnOutcome }

    /// Slash commands the agent advertises. Empty when the Hub does not know
    /// them, so a composer may only offer what is listed, never assume.
    public var commands: [AdvertisedCommand] { state?.commands ?? [] }

    public var sendReason: String? { state?.sendMessage.reason ?? (operationEpoch == nil ? "Waiting for conversation state" : nil) }

    /// Sends now when the host can take a message and nothing is waiting
    /// ahead of it; otherwise the message joins the queue, which empties by
    /// itself as the host becomes ready. Files are never queued: they go out
    /// only while sending is open.
    public func send(text: String) {
        guard attachments.isEmpty else {
            sendWithAttachments(text: text)
            return
        }
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        if queuedMessages.isEmpty, canSend, socketCanCarry, let operationEpoch {
            enqueue(text: text, operationEpoch: operationEpoch)
            return
        }
        queuedMessages.append(ConversationQueuedMessage(text: text))
        flushQueuedMessages()
    }

    public var steerableTurnID: String? {
        guard state?.phase == "working" && state?.pendingRequest == nil
            && state?.steerTurnId != nil && operationEpoch != nil && socketState == .open
            && !operations.contains(where: { $0.status == .sending })
            && queueChange?.isInFlight != true
        else { return nil }
        return state?.steerTurnId
    }

    /// Sends the current draft to the selected turn. Keep it editable if
    /// steering became unavailable before the tap was handled.
    public func steerDraft(expectedTurnID: String) {
        guard attachments.isEmpty, steer(text: draft, expectedTurnID: expectedTurnID) else { return }
        draft = ""
    }

    public func steerQueuedMessage(_ id: String, expectedTurnID: String) {
        if let message = hostQueuedMessages.first(where: { $0.id == id }) {
            guard steerableTurnID == expectedTurnID else { return }
            change(message, .steer(turnID: expectedTurnID))
            return
        }
        guard let index = queuedMessages.firstIndex(where: { $0.id == id }),
              steer(text: queuedMessages[index].text, expectedTurnID: expectedTurnID)
        else { return }
        queuedMessages.remove(at: index)
    }

    private func steer(text: String, expectedTurnID: String) -> Bool {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard steerableTurnID == expectedTurnID, let operationEpoch,
              !text.isEmpty, !text.hasPrefix("/")
        else { return false }
        enqueue(text: text, operationEpoch: operationEpoch, steerTurnId: expectedTurnID)
        return true
    }

    /// Messages the host holds and can still give back, oldest first.
    var hostQueuedMessages: [ConversationQueuedMessage] {
        guard state?.withdrawMessage?.enabled == true else { return [] }
        let canChange = operationEpoch != nil && socketState == .open && queueChange?.isInFlight != true
        return transcript.items.compactMap { item in
            guard case .message("user", let text, .queued) = item.kind else { return nil }
            return ConversationQueuedMessage(
                id: item.id, text: text, isOnHost: true, canChange: canChange,
                failure: queueChange?.itemID == item.id ? queueChange?.failure : nil
            )
        }
    }

    /// Everything still waiting, in the order it goes out.
    public var waitingMessages: [ConversationQueuedMessage] { hostQueuedMessages + queuedMessages }

    /// Returns a queued message's text to the composer, after anything
    /// already typed, and takes it out of the queue. Sending it again puts
    /// it at the back.
    public func editQueuedMessage(_ id: String) {
        if let message = hostQueuedMessages.first(where: { $0.id == id }) {
            change(message, .edit)
            return
        }
        guard let index = queuedMessages.firstIndex(where: { $0.id == id }) else { return }
        appendToDraft(queuedMessages.remove(at: index).text)
    }

    public func removeQueuedMessage(_ id: String) {
        if let message = hostQueuedMessages.first(where: { $0.id == id }) {
            change(message, .remove)
            return
        }
        queuedMessages.removeAll { $0.id == id }
    }

    private func appendToDraft(_ text: String) {
        draft = draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? text : draft + "\n\n" + text
    }

    private func change(_ message: ConversationQueuedMessage, _ kind: ConversationQueueChange.Kind) {
        guard message.canChange, let operationEpoch else { return }
        let change = ConversationQueueChange(id: UUID().uuidString, itemID: message.id, text: message.text, kind: kind)
        queueChange = change
        let request: ConversationClientMessage = switch kind {
        case .edit, .remove:
            .withdrawMessage(operationEpoch: operationEpoch, operationId: change.id, itemId: message.id)
        case .steer(let turnID):
            .steerMessage(
                operationEpoch: operationEpoch, operationId: change.id,
                expectedTurnId: turnID, text: message.text, queuedItemId: message.id
            )
        }
        let socket = socket
        Task {
            do {
                guard let socket else { throw ConversationSocketError.notConnected }
                try await socket.send(request)
            } catch {
                guard queueChange?.id == change.id, queueChange?.isInFlight == true else { return }
                queueChange?.isInFlight = false
                queueChange?.failure = "Not changed. Reconnect and try again."
            }
        }
    }

    private func applyQueueChangeResult(status: String, reason: String?) {
        guard let change = queueChange, change.isInFlight else { return }
        switch status {
        case "accepted", "queued":
            // The host's own update takes the row away. The text comes back
            // only now, so it can never be both delivered and in the draft.
            if change.kind == .edit { appendToDraft(change.text) }
            queueChange = nil
        case "refused":
            queueChange?.isInFlight = false
            queueChange?.failure = reason ?? "The host did not change this message."
        default:
            queueChange?.isInFlight = false
            queueChange?.failure = "Not confirmed. Check whether it is still queued."
        }
    }

    /// Sends the oldest queued message once the host can take one. One at a
    /// time: the next waits until the previous has reached the transcript
    /// (or settled), so the agent sees them in order and a busy host is
    /// asked again only after it has reported its new state.
    func flushQueuedMessages() {
        guard let next = queuedMessages.first,
              canSend, socketCanCarry, let operationEpoch,
              !operations.contains(where: { $0.status == .sending || $0.status == .queued })
        else { return }
        queuedMessages.removeFirst()
        enqueue(text: next.text, operationEpoch: operationEpoch)
    }

    /// A reconnecting or stopped socket may still hold a state that says
    /// sending is open; a queued message waits for the socket instead.
    private var socketCanCarry: Bool {
        switch socketState {
        case .idle, .open: true
        case .connecting, .reconnecting, .stopped: false
        }
    }

    func enqueue(text: String, operationEpoch: String, steerTurnId: String? = nil) {
        let operation = ConversationOperation(
            id: UUID().uuidString, text: text, operationEpoch: operationEpoch, steerTurnId: steerTurnId
        )
        operations.append(operation)
        appendOptimisticItem(for: operation)
        persistNow()
        send(operation: operation)
    }

    /// An explicit retry is always a new operation. In particular, ambiguous
    /// operations may already have reached the kernel and must never be replayed.
    /// The settled record it replaces is dismissed, so one explicit choice
    /// cannot be offered, and taken, twice.
    public func retry(_ operationID: String) {
        guard let operation = operations.first(where: { $0.id == operationID }),
              operation.status != .sending, operation.status != .queued,
              operation.steerTurnId == nil, canSend
        else { return }
        dismissOperation(operationID)
        send(text: operation.text)
    }

    /// Forgets a settled operation the person has reviewed, along with its
    /// transcript row. One still sending stays: its outcome is still coming.
    public func dismissOperation(_ operationID: String) {
        guard let index = operations.firstIndex(where: { $0.id == operationID }),
              operations[index].status != .sending && operations[index].status != .queued
        else { return }
        let operation = operations.remove(at: index)
        removeItems([operation.optimisticItemID])
        publishImmediately()
        persistNow()
    }

    /// Returns a settled operation's exact text to the composer for editing,
    /// after anything already typed, and dismisses the operation. Nothing is
    /// sent until the person sends it.
    public func editOperation(_ operationID: String) {
        guard let operation = operations.first(where: { $0.id == operationID }),
              operation.status != .sending && operation.status != .queued
        else { return }
        appendToDraft(operation.text)
        dismissOperation(operationID)
    }

    private func appendOptimisticItem(for operation: ConversationOperation) {
        let local = ConversationItem(
            id: "operation:\(operation.id)",
            ordinal: UInt64.max - UInt64(operations.count),
            createdAt: ISO8601DateFormatter().string(from: operation.createdAt),
            kind: .message(role: "user", text: operation.text, status: .submitted)
        )
        upsert([local])
        publishImmediately()
    }

    func mergeOptimisticItems() {
        for operation in operations where (operation.status == .sending || operation.status == .queued) && (operation.itemId.map { !transcript.contains($0) } ?? true) {
            let id = "operation:\(operation.id)"
            guard !transcript.contains(id) else { continue }
            upsert([ConversationItem(
                id: id,
                ordinal: UInt64.max - UInt64(operations.firstIndex(where: { $0.id == operation.id }) ?? 0),
                createdAt: ISO8601DateFormatter().string(from: operation.createdAt),
                kind: .message(role: "user", text: operation.text, status: .submitted)
            )])
        }
    }

    func applyOperationResult(operationID: String, status: String, itemID: String?, reason: String?) {
        if queueChange?.id == operationID {
            applyQueueChangeResult(status: status, reason: reason)
            return
        }
        if cancelAttempt?.id == operationID {
            switch status {
            case "accepted": cancelAttempt?.status = .accepted
            case "refused": cancelAttempt?.status = .refused
            default: cancelAttempt?.status = .ambiguous
            }
            cancelAttempt?.reason = reason
            pruneSettledResolveAttempts()
            return
        }
        if resolveAttempts.contains(where: { $0.id == operationID }) {
            applyResolveResult(operationID: operationID, status: status, reason: reason)
            return
        }
        guard let index = operations.firstIndex(where: { $0.id == operationID }) else { return }
        switch status {
        case "accepted", "queued":
            if status == "queued" { operations[index].status = .queued }
            operations[index].itemId = itemID
            // Keep the optimistic row until the canonical item is actually
            // observed. An accepted action precedes transcript observation and
            // removing it here would make the person's message blink away.
            if let itemID, transcript.contains(itemID) {
                removeItems(["operation:\(operationID)"])
                operations.remove(at: index)
            }
        case "refused":
            operations[index].status = .refused
            operations[index].reason = reason ?? "The host refused this message."
            // A refused message never reached the conversation, so it must
            // not stay drawn as though it had; the operation keeps its text.
            removeItems([operations[index].optimisticItemID])
        case "ambiguous":
            operations[index].status = .ambiguous
            operations[index].reason = reason ?? "It is unknown whether the host received this message."
        case "unknown":
            // The gateway retains no receipt for this id. It is not new work:
            // review it rather than send it again.
            operations[index].status = .manualReview
            operations[index].reason = reason ?? "The host has no record of this message; review before sending again."
        default:
            operations[index].status = .manualReview
            operations[index].reason = reason ?? "The host returned an unknown operation result."
        }
        publishImmediately()
        persistNow()
    }

    /// Returns whether any operation completed, so the caller records it now.
    @discardableResult
    func mergeAcceptedOperations(with upserts: [ConversationItem]) -> Bool {
        let IDs = Set(upserts.map(\.id))
        var completed = operations.filter { $0.itemId.map(IDs.contains) == true }

        // The agent chooses the authoritative transcript id only after the kernel
        // accepts input, so an accepted result may have no correlation id.
        // Reconcile those submissions in order by exact normalized content
        // within the advertised retry window, as the architecture requires.
        var remaining = operations.filter {
            ($0.status == .sending || $0.status == .queued)
                && $0.itemId == nil
                && Date.now.timeIntervalSince($0.createdAt) <= retentionSeconds
        }
        for item in upserts.sorted(by: { $0.ordinal < $1.ordinal }) {
            guard case .message(let role, let text, let status) = item.kind,
                  role == "user", status == .observed,
                  let match = remaining.firstIndex(where: {
                      $0.text.trimmingCharacters(in: .whitespacesAndNewlines)
                          == text.trimmingCharacters(in: .whitespacesAndNewlines)
                  })
            else { continue }
            completed.append(remaining.remove(at: match))
        }
        removeItems(Set(completed.map { "operation:\($0.id)" }))
        let completedIDs = Set(completed.map(\.id))
        operations.removeAll { completedIDs.contains($0.id) }
        return !completed.isEmpty
    }

    func replayRetainedOperations() {
        let now = Date.now
        // Ambiguous outcomes are reconciled from the receipt, never redispatched.
        if let attempt = cancelAttempt, attempt.isInFlight || attempt.status == .ambiguous {
            Task { try? await socket?.send(.operationStatus(operationId: attempt.id)) }
        }
        if let change = queueChange, change.isInFlight {
            Task { try? await socket?.send(.operationStatus(operationId: change.id)) }
        }
        for operation in operations where operation.status == .ambiguous || operation.status == .queued {
            Task { try? await socket?.send(.operationStatus(operationId: operation.id)) }
        }
        // An answer whose outcome was lost with the connection is asked
        // about, never sent again.
        for attempt in resolveAttempts where attempt.status == .sending || attempt.status == .ambiguous {
            Task { try? await socket?.send(.operationStatus(operationId: attempt.id)) }
        }
        for index in operations.indices where operations[index].status == .sending {
            guard now.timeIntervalSince(operations[index].createdAt) <= retentionSeconds else {
                operations[index].status = .manualReview
                operations[index].reason = "The retry window expired; review and send again with a new operation."
                continue
            }
            guard operations[index].operationEpoch == operationEpoch else {
                operations[index].status = .manualReview
                operations[index].reason = "The conversation operation epoch changed; review before retrying."
                continue
            }
            send(operation: operations[index])
        }
        persistNow()
    }

    private func send(operation: ConversationOperation) {
        Task {
            do {
                let message: ConversationClientMessage
                if let turn = operation.steerTurnId {
                    message = .steerMessage(
                        operationEpoch: operation.operationEpoch,
                        operationId: operation.id,
                        expectedTurnId: turn,
                        text: operation.text
                    )
                } else {
                    message = .sendMessage(
                        operationEpoch: operation.operationEpoch,
                        operationId: operation.id,
                        text: operation.text
                    )
                }
                try await socket?.send(message)
            } catch let error as ConversationSocketError where error == .notConnected {
                // The reconnect path will replay this ID only while retention
                // permits it. It stays visible immediately either way.
            } catch {
                connectionError = error.localizedDescription
            }
        }
    }

    func markSendingOperationsForManualReview(reason: String) {
        for index in operations.indices where operations[index].status == .sending {
            operations[index].status = .manualReview
            operations[index].reason = reason
        }
    }
}
