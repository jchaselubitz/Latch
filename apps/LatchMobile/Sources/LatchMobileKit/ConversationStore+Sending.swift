import Foundation

// MARK: - Sending

extension ConversationStore {
    public var canSend: Bool {
        isWritable && !awaitingQueueSnapshot && state?.sendMessage.enabled == true && operationEpoch != nil
    }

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
        guard isWritable else { return }
        guard attachments.isEmpty else {
            sendWithAttachments(text: text)
            return
        }
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        if state?.phase == "working", queueOnHost(text: text) { return }
        if queuedMessages.isEmpty, canSend, socketCanCarry, connectionError == nil,
           state?.phase != "working", state?.pendingRequest == nil, let operationEpoch {
            enqueue(text: text, operationEpoch: operationEpoch)
            return
        }
        _ = queueOnDevice(text: text)
    }

    public var canQueueOnHost: Bool {
        canSend && socketState == .open && connectionError == nil
            && state?.pendingRequest == nil && state?.offeredHostQueueTiming != nil
            && queuedMessages.isEmpty
    }

    /// Commits the host offer even if the turn ended since it was drawn.
    @discardableResult
    public func queueOnHost(text: String) -> Bool {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canQueueOnHost, attachments.isEmpty, !isUploadingAttachments,
              let operationEpoch, Self.isQueueable(text) else { return false }
        enqueue(text: text, operationEpoch: operationEpoch)
        return true
    }

    @discardableResult
    public func queueOnDevice(text: String) -> Bool {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard isWritable, attachments.isEmpty, !isUploadingAttachments, Self.isQueueable(text) else { return false }
        queuedMessages.append(ConversationQueuedMessage(text: text))
        flushQueuedMessages()
        return true
    }

    private static func isQueueable(_ text: String) -> Bool {
        !text.isEmpty && !text.hasPrefix("/") && !text.hasPrefix("!") && text.utf8.count <= maximumMessageBytes
    }

    /// Whether Send starts a new turn now: the socket is open, the host takes
    /// messages and is neither working nor waiting on a request, and nothing
    /// waits on this phone ahead of it. Staged files may go with it.
    public var canSendNow: Bool {
        canSend && socketState == .open && connectionError == nil && !isUploadingAttachments
            && state?.phase != "working" && state?.pendingRequest == nil
            && queuedMessages.isEmpty && !hasHostQueueAhead
    }

    /// Why Send would not start a new turn now, or nil when it would.
    public var sendNowBlockedReason: String? {
        guard !canSendNow else { return nil }
        if !isWritable { return "This device can no longer send messages here." }
        if socketState != .open || connectionError != nil || awaitingQueueSnapshot { return "Reconnect to send." }
        if isUploadingAttachments { return "Files are still being sent." }
        if state?.pendingRequest != nil { return "Answer the request before sending." }
        if state?.phase == "working" || !queuedMessages.isEmpty || state?.sendMessage.enabled == true {
            return attachments.isEmpty ? "Agent got busy. Queue instead." : "Wait until the agent is ready to send these files."
        }
        return sendReason.map(ConversationSentence.make) ?? "Sending unavailable."
    }

    /// Sends the text, with every staged file, as a new turn now, or does
    /// nothing and returns false. Unlike `send(text:)`, it never lets the
    /// message wait, on this phone or on the host: a Send drawn while the
    /// agent was idle must not become a queued message because it got busy
    /// before the tap was handled. Files are checked again after they upload.
    @discardableResult
    public func sendNow(text: String) -> Bool {
        guard canSendNow, let operationEpoch else { return false }
        guard attachments.isEmpty else {
            sendWithAttachments(text: text, requiringIdleAgent: true)
            return true
        }
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return false }
        enqueue(text: text.trimmingCharacters(in: .whitespacesAndNewlines), operationEpoch: operationEpoch)
        return true
    }

    /// The most UTF-8 bytes of text the Hub takes in one message.
    public static let maximumMessageBytes = 16 * 1024

    /// Whether a message sent now goes straight to the agent as a new turn:
    /// the socket is open, the host takes messages and is neither working
    /// nor waiting on a request, and nothing is ahead of it, whether waiting
    /// on this phone, held by the host or still on its way. Unlike
    /// `send(text:)`, `sendDirectly(text:)` never falls back to a queue.
    public var canSendDirectly: Bool {
        attachments.isEmpty && !isUploadingAttachments
            && canSend && socketState == .open && connectionError == nil
            && state?.phase != "working" && state?.pendingRequest == nil
            && queuedMessages.isEmpty && !hasHostQueueAhead
            && !operations.contains(where: { $0.status == .sending || $0.status == .queued })
    }

    /// Sends exactly `text`, unchanged, as one new operation now, or does
    /// nothing and returns false. True means the operation is minted and
    /// recorded, before the host answers; its outcome then arrives like any
    /// send's, and recovery treats it the same way.
    ///
    /// For messages that must not wait: nothing is put in this phone's queue,
    /// nothing is steered into a running turn, and no files go with it. The
    /// caller clears its draft only on true.
    @discardableResult
    public func sendDirectly(text: String) -> Bool {
        guard canSendDirectly, let operationEpoch,
              !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              text.utf8.count <= Self.maximumMessageBytes
        else { return false }
        enqueue(text: text, operationEpoch: operationEpoch)
        return true
    }

    public var steerableTurnID: String? {
        guard steerHoldReason == nil else { return nil }
        return state?.steerTurnId
    }

    /// Why the running turn the host offers for steering cannot be steered
    /// right now. Nil when it can, and nil when no turn is offered at all:
    /// then steering is not supported here, rather than held.
    public var steerHoldReason: String? {
        guard state?.phase == "working", state?.steerTurnId != nil else { return nil }
        if !isWritable { return "This device can no longer steer here." }
        if state?.pendingRequest != nil { return "Answer the request first." }
        if operationEpoch == nil || socketState != .open || connectionError != nil || awaitingQueueSnapshot {
            return "Reconnect to steer."
        }
        if operations.contains(where: { $0.status == .sending }) {
            return "Wait for the last message to arrive."
        }
        if queueChange?.isInFlight == true { return "A change to a queued message is under way." }
        return nil
    }

    /// Steers this phone has sent that the turn has not shown yet, oldest
    /// first. They are not waiting messages and not yet history.
    public var pendingSteers: [ConversationPendingSteer] {
        operations.compactMap { operation in
            guard operation.steerTurnId != nil, operation.status == .sending else { return nil }
            return ConversationPendingSteer(id: operation.id, isChecking: socketState != .open)
        }
    }

    /// Sends the current draft to the selected turn. Keep it editable if
    /// steering became unavailable before the tap was handled.
    public func steerDraft(expectedTurnID: String) {
        guard attachments.isEmpty, !isUploadingAttachments,
              steer(text: draft, expectedTurnID: expectedTurnID)
        else { return }
        draft = ""
    }

    @discardableResult
    public func steerQueuedMessage(_ id: String, expectedTurnID: String) -> Bool {
        if let message = hostQueuedMessages.first(where: { $0.id == id }) {
            guard steerableTurnID == expectedTurnID else { return false }
            return change(message, .steer(turnID: expectedTurnID))
        }
        guard let index = queuedMessages.firstIndex(where: { $0.id == id }),
              steer(text: queuedMessages[index].text, expectedTurnID: expectedTurnID)
        else { return false }
        queuedMessages.remove(at: index)
        return true
    }

    private func steer(text: String, expectedTurnID: String) -> Bool {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard steerableTurnID == expectedTurnID, let operationEpoch,
              Self.isQueueable(text)
        else { return false }
        enqueue(text: text, operationEpoch: operationEpoch, steerTurnId: expectedTurnID)
        return true
    }

    /// Messages the host holds, oldest first, whether or not the host lets
    /// them change: seeing a message wait and being able to take it back are
    /// separate. Each appears once, by the host's item id, even before its
    /// row arrives. One that may be an unconfirmed send's own row arriving
    /// first is held back until the receipt says whose it is.
    var hostQueuedMessages: [ConversationQueuedMessage] {
        let withdraw = state?.withdrawMessage
        let deferred = deferredQueuedItemIDs
        var listed = Set<String>()
        var rows: [ConversationQueuedMessage] = transcript.items.compactMap { item in
            guard case .message("user", let text, _) = item.kind,
                  let delivery = item.waitingQueueActivity,
                  !deferred.contains(item.id),
                  acceptedQueueChanges[item.id] != .edit, acceptedQueueChanges[item.id] != .remove
            else { return nil }
            listed.insert(item.id)
            let change = queueChange?.itemID == item.id ? queueChange : nil
            var activity = delivery
            if delivery == .waiting, case .steer = acceptedQueueChanges[item.id] {
                activity = .steering
            } else if delivery == .waiting, let change, change.isInFlight {
                activity = change.isChecking || socketState != .open ? .checking : change.kind.activity
            }
            let hold: String? = switch activity {
            case .handingOff: "The host is handing this message to the agent."
            case .checking: "Checking delivery."
            default: withdraw.flatMap { changeHoldReason($0, activity: activity) }
            }
            return ConversationQueuedMessage(
                id: item.id, text: text, isOnHost: true, canChange: withdraw != nil && hold == nil,
                failure: activity == .waiting ? change?.failure : nil, holdReason: hold, activity: activity,
                hostQueueTiming: state?.offeredHostQueueTiming
            )
        }
        // The receipt came first: the host holds it, its row is on its way.
        for operation in operations where operation.status == .queued && operation.steerTurnId == nil {
            let id = operation.itemId ?? operation.optimisticItemID
            guard !listed.contains(id), !transcript.contains(id) else { continue }
            listed.insert(id)
            rows.append(ConversationQueuedMessage(
                id: id, text: operation.text, isOnHost: true, canChange: false,
                holdReason: withdraw == nil ? nil : "Waiting for the host to list this message.",
                hostQueueTiming: state?.offeredHostQueueTiming
            ))
        }
        return rows
    }

    /// Why a message the host holds cannot be changed now, or nil when it
    /// can, given that the host supports changing waiting messages.
    private func changeHoldReason(
        _ withdraw: OperationAvailability, activity: ConversationQueuedMessage.Activity
    ) -> String? {
        if !withdraw.enabled {
            return withdraw.reason.map(ConversationSentence.make) ?? "Queued messages cannot be changed right now."
        }
        if !isWritable { return "This device can no longer change messages here." }
        if activity != .waiting { return "A change to this message is already under way." }
        if operationEpoch == nil || socketState != .open || connectionError != nil || awaitingQueueSnapshot {
            return "Reconnect to change this message."
        }
        if queueChange?.isInFlight == true { return "Another change is still on its way." }
        return nil
    }

    /// Everything still waiting, in the order it goes out: the host's
    /// messages first, then this phone's.
    public var waitingMessages: [ConversationQueuedMessage] {
        hostQueuedMessages + (isWritable ? queuedMessages : queuedMessages.map {
            ConversationQueuedMessage(
                id: $0.id, text: $0.text, canChange: false, failure: $0.failure,
                holdReason: "This device can no longer change messages here."
            )
        })
    }

    private var hasHostQueueAhead: Bool {
        hostQueuedMessages.contains { transcript.item(id: $0.id)?.queueDelivery?.phase != "uncertain" }
    }

    /// Every transcript id a waiting message stands for: its own row, held
    /// back rows and the optimistic rows of sends the host has queued. None
    /// of them is history yet, so the transcript leaves them all out.
    public var waitingItemIDs: Set<String> {
        var ids = Set(waitingMessages.map(\.id))
        for item in transcript.items {
            if case .message("user", _, _) = item.kind,
               item.waitingQueueActivity != nil || item.queueDelivery?.phase == "refused" { ids.insert(item.id) }
        }
        for operation in operations where operation.status == .queued && operation.steerTurnId == nil {
            ids.insert(operation.optimisticItemID)
        }
        return ids
    }

    public var hostQueueRefusals: [ConversationItem] {
        transcript.items.filter {
            $0.queueDelivery?.phase == "refused" && !dismissedHostQueueRefusals.contains($0.id)
        }
    }

    @discardableResult
    public func resolveHostQueueRefusal(_ itemID: String, edit: Bool) -> Bool {
        guard isWritable, !dismissedHostQueueRefusals.contains(itemID),
              let item = transcript.item(id: itemID), item.queueDelivery?.phase == "refused",
              case .message("user", let text, _) = item.kind else { return false }
        if edit {
            guard draftConflict == nil else { return false }
            appendToDraft(text)
        }
        dismissedHostQueueRefusals.insert(itemID)
        return true
    }

    /// Host-queued rows not yet accounted for while a send is unconfirmed.
    private var deferredQueuedItemIDs: Set<String> {
        guard hasUnconfirmedLegacySend else { return [] }
        let claimed = Set(operations.compactMap(\.itemId))
        var deferred = Set<String>()
        for item in transcript.items {
            guard case .message("user", _, .queued) = item.kind, item.queueDelivery == nil,
                  !settledQueuedItemIDs.contains(item.id), !claimed.contains(item.id)
            else { continue }
            deferred.insert(item.id)
        }
        return deferred
    }

    private var hasUnconfirmedLegacySend: Bool {
        operations.contains { $0.status == .sending && $0.steerTurnId == nil && $0.requiresQueueIdentity != true }
    }

    /// Accounts for the host's queued rows after every change. With no send
    /// unconfirmed, every row is accounted for. Accepted changes are
    /// forgotten once the row is no longer queued.
    func reconcileQueuedItems() {
        var queued = Set<String>()
        for item in transcript.items {
            if case .message("user", _, .queued) = item.kind { queued.insert(item.id) }
        }
        if !hasUnconfirmedLegacySend {
            settledQueuedItemIDs = queued
        } else {
            settledQueuedItemIDs.formIntersection(queued)
        }
        acceptedQueueChanges = acceptedQueueChanges.filter { queued.contains($0.key) }
    }

    /// Returns a queued message's text to the composer, after anything
    /// already typed, and takes it out of the queue. Sending it again puts
    /// it at the back. One the host holds comes back only once the host
    /// confirms it was withdrawn; a refusal leaves the draft as it is.
    public func editQueuedMessage(_ id: String) {
        if let message = hostQueuedMessages.first(where: { $0.id == id }) {
            change(message, .edit)
            return
        }
        guard isWritable, let index = queuedMessages.firstIndex(where: { $0.id == id }) else { return }
        let message = queuedMessages.remove(at: index)
        returnToDraft(message.text, id: message.id)
    }

    public func removeQueuedMessage(_ id: String) {
        guard isWritable else { return }
        if let message = hostQueuedMessages.first(where: { $0.id == id }) {
            change(message, .remove)
            return
        }
        queuedMessages.removeAll { $0.id == id }
    }

    /// Why text given back now would have to wait rather than join the
    /// draft, or nil when the draft can take it.
    public var draftConflict: String? {
        if isUploadingAttachments { return "Wait for the current message to finish sending." }
        if !attachments.isEmpty { return "Send or remove the staged files before editing." }
        if state?.pendingRequest != nil { return "Answer the request first." }
        return nil
    }

    /// Whether a queued message is on its way back to the draft.
    public var isReturningText: Bool {
        guard let change = queueChange, change.isInFlight else { return false }
        return change.kind == .edit
    }

    /// Adds returned text to the end of the draft, after a blank line, once
    /// nothing conflicts with it. False, and nothing changes, otherwise.
    @discardableResult
    public func adoptReturnedText(_ id: String) -> Bool {
        guard isWritable, draftConflict == nil,
              let index = returnedTexts.firstIndex(where: { $0.id == id }) else { return false }
        appendToDraft(returnedTexts.remove(at: index).text)
        return true
    }

    public func discardReturnedText(_ id: String) {
        returnedTexts.removeAll { $0.id == id }
    }

    /// Forgets everything unsent this phone holds for the conversation: the
    /// draft, its files, its queue and any returned text. For when access is
    /// lost, so none of it can come back.
    public func discardUnsentContent() {
        draft = ""
        queuedMessages = []
        returnedTexts = []
        queueChange = nil
        if isUploadingAttachments { attachmentSendTask?.cancel() }
        else { attachments = [] }
    }

    private func returnToDraft(_ text: String, id: String) {
        if draftConflict == nil {
            appendToDraft(text)
        } else {
            returnedTexts.append(ConversationReturnedText(id: id, text: text))
        }
    }

    private func appendToDraft(_ text: String) {
        draft = draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? text : draft + "\n\n" + text
    }

    @discardableResult
    private func change(_ message: ConversationQueuedMessage, _ kind: ConversationQueueChange.Kind) -> Bool {
        guard isWritable, message.canChange, message.activity == .waiting,
              queueChange?.isInFlight != true, let operationEpoch
        else { return false }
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
        dispatchObserver?(request)
        let socket = socket
        Task {
            guard isWritable, self.socket === socket, self.operationEpoch == operationEpoch,
                  queueChange?.id == change.id else { return }
            do {
                guard let socket else { throw ConversationSocketError.notConnected }
                try await socket.send(request)
            } catch ConversationSocketError.notConnected {
                guard queueChange?.id == change.id, queueChange?.isInFlight == true else { return }
                queueChange?.isInFlight = false
                queueChange?.failure = "Not changed. Reconnect and try again."
            } catch {
                guard queueChange?.id == change.id, queueChange?.isInFlight == true else { return }
                queueChange?.isChecking = true
                dispatchStatusQuery(change.id)
            }
        }
        return true
    }

    private func applyQueueChangeResult(status: String, reason: String?) {
        guard let change = queueChange, change.isInFlight else { return }
        switch status {
        case "accepted", "queued":
            // The host's own update takes the row away. The text comes back
            // only now, so it can never be both delivered and in the draft.
            // Until that update, the row is not offered again.
            acceptedQueueChanges[change.itemID] = change.kind
            if change.kind == .edit, isWritable { returnToDraft(change.text, id: change.id) }
            queueChange = nil
        case "refused":
            queueChange?.isInFlight = false
            queueChange?.isChecking = false
            queueChange?.failure = reason ?? "The host did not change this message."
        default:
            queueChange?.isInFlight = false
            queueChange?.isChecking = false
            queueChange?.failure = "Not confirmed. Check whether it is still queued."
        }
    }

    /// Sends the oldest queued message once the host can take one. One at a
    /// time: the next waits until the previous has reached the transcript
    /// (or settled), so the agent sees them in order and a busy host is
    /// asked again only after it has reported its new state.
    func flushQueuedMessages() {
        guard isWritable, let next = queuedMessages.first,
              canSend, socketCanCarry, connectionError == nil, let operationEpoch,
              state?.phase != "working", state?.pendingRequest == nil,
              !hasHostQueueAhead,
              !operations.contains(where: { $0.status == .sending || $0.status == .queued })
        else { return }
        queuedMessages.removeFirst()
        enqueue(text: next.text, operationEpoch: operationEpoch)
    }

    /// A reconnecting or stopped socket may still hold a state that says
    /// sending is open; a queued message waits for the socket instead.
    var socketCanCarry: Bool {
        switch socketState {
        case .idle, .open: true
        case .connecting, .reconnecting, .stopped: false
        }
    }

    func enqueue(text: String, operationEpoch: String, steerTurnId: String? = nil) {
        var operation = ConversationOperation(
            id: UUID().uuidString, text: text, operationEpoch: operationEpoch, steerTurnId: steerTurnId
        )
        if steerTurnId == nil, state?.hostQueueTiming != nil {
            operation.requiresQueueIdentity = true
        }
        // Rows queued before this send cannot be its own.
        if !hasUnconfirmedLegacySend {
            reconcileQueuedItems()
        }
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
        let operation = operations[index]
        let canonicalID = itemID ?? operation.itemId ?? operation.canonicalQueueItemID
        if transcript.item(id: canonicalID)?.queueDelivery != nil {
            // The canonical lifecycle is newer or more precise than a receipt
            // such as "ambiguous". It represents the send even after refusal.
            removeItems([operation.optimisticItemID])
            operations.remove(at: index)
            reconcileQueuedItems()
            publishImmediately()
            persistNow()
            return
        }
        switch status {
        case "accepted", "queued":
            if status == "queued" { operations[index].status = .queued }
            operations[index].itemId = itemID
            if status == "queued", let itemID { settledQueuedItemIDs.insert(itemID) }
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
            if operation.requiresQueueIdentity == true { removeItems([operation.optimisticItemID]) }
        case "unknown":
            // The gateway retains no receipt for this id. It is not new work:
            // review it rather than send it again.
            operations[index].status = .manualReview
            operations[index].reason = reason ?? "The host has no record of this message; review before sending again."
        default:
            operations[index].status = .manualReview
            operations[index].reason = reason ?? "The host returned an unknown operation result."
        }
        reconcileQueuedItems()
        publishImmediately()
        persistNow()
    }

    /// Returns whether any operation completed, so the caller records it now.
    @discardableResult
    func mergeAcceptedOperations(with upserts: [ConversationItem]) -> Bool {
        let IDs = Set(upserts.map(\.id))
        let lifecycleIDs = Set(upserts.lazy.filter { $0.queueDelivery != nil }.map(\.id))
        var completed = operations.filter {
            if $0.itemId.map(IDs.contains) == true { return true }
            if $0.requiresQueueIdentity == true { return IDs.contains($0.canonicalQueueItemID) }
            return !lifecycleIDs.isEmpty && lifecycleIDs.contains($0.canonicalQueueItemID)
        }
        // An item another operation's receipt already names is that
        // operation's, however alike their text.
        let claimed = Set(operations.compactMap(\.itemId))

        // The agent chooses the authoritative transcript id only after the kernel
        // accepts input, so an accepted result may have no correlation id.
        // Reconcile those submissions in order by exact normalized content
        // within the advertised retry window, as the architecture requires.
        var remaining = operations.filter {
            ($0.status == .sending || $0.status == .queued)
                && $0.itemId == nil
                && $0.requiresQueueIdentity != true
                && Date.now.timeIntervalSince($0.createdAt) <= retentionSeconds
        }
        for item in upserts.sorted(by: { $0.ordinal < $1.ordinal }) {
            guard item.queueDelivery == nil, case .message(let role, let text, let status) = item.kind,
                  role == "user", status == .observed, !claimed.contains(item.id),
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
            queueChange?.isChecking = true
            dispatchStatusQuery(change.id)
        }
        for operation in operations where operation.status == .ambiguous || operation.status == .queued {
            dispatchStatusQuery(operation.id)
        }
        // An answer whose outcome was lost with the connection is asked
        // about, never sent again.
        for attempt in resolveAttempts where attempt.status == .sending || attempt.status == .ambiguous {
            Task { try? await socket?.send(.operationStatus(operationId: attempt.id)) }
        }
        for index in operations.indices where operations[index].status == .sending {
            if operations[index].requiresQueueIdentity == true {
                dispatchStatusQuery(operations[index].id)
                continue
            }
            guard isWritable else { continue }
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

    /// Asks what became of an operation. Never sends it again.
    private func dispatchStatusQuery(_ operationID: String) {
        let message = ConversationClientMessage.operationStatus(operationId: operationID)
        dispatchObserver?(message)
        let socket = socket
        Task { try? await socket?.send(message) }
    }

    private func send(operation: ConversationOperation) {
        let message: ConversationClientMessage = if let turn = operation.steerTurnId {
            .steerMessage(
                operationEpoch: operation.operationEpoch,
                operationId: operation.id,
                expectedTurnId: turn,
                text: operation.text
            )
        } else {
            .sendMessage(
                operationEpoch: operation.operationEpoch,
                operationId: operation.id,
                text: operation.text
            )
        }
        dispatchObserver?(message)
        let socket = socket
        Task {
            guard isWritable, self.socket === socket, operationEpoch == operation.operationEpoch else { return }
            do {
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

private extension ConversationItem {
    var waitingQueueActivity: ConversationQueuedMessage.Activity? {
        switch queueDelivery?.phase {
        case "held": .waiting
        case "handoffPending": .handingOff
        case "delivered", "refused": nil
        case .some: .checking
        case nil:
            if case .message("user", _, .queued) = kind { .waiting } else { nil }
        }
    }
}
