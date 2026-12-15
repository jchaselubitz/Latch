import Foundation

// MARK: - Connection

extension ConversationStore {
    /// Restored content is already published by init; this only begins network
    /// observation. Keeping the store in AppModel means leaving a chat does not
    /// restart from the beginning when the view returns.
    public func start() {
        guard !isStarted else { return }
        isStarted = true
        let id = UUID()
        socketID = id
        let socket = makeSocket(id: id)
        self.socket = socket
        Task { await socket.start(position: resumePosition) }
    }

    public func stop() {
        // Stopping precedes suspension, so nothing waits on the throttle.
        flushPersistence()
        isStarted = false
        if let socket { Task { await socket.stop() } }
        socket = nil
        socketID = nil
        awaitingQueueSnapshot = false
        socketState = .stopped
    }

    public func reconnect(using gateway: LatchGateway, operationRetentionSeconds: Int) {
        self.gateway = gateway
        retentionSeconds = TimeInterval(max(0, operationRetentionSeconds))
        let shouldRestart = isStarted
        stop()
        if shouldRestart { start() }
    }

    private var resumePosition: ConversationResumePosition {
        ConversationResumePosition(generation: generation, afterRevision: generation == nil ? nil : revision, operationEpoch: operationEpoch)
    }

    private func makeSocket(id: UUID) -> ConversationSocket {
        ConversationSocket(
            makeConnection: { [weak self, gateway, sessionID] position in
                let needsSnapshot = await self?.awaitingQueueSnapshot == true
                return try await gateway.openConversation(
                    sessionID: sessionID, position: needsSnapshot ? ConversationResumePosition() : position
                )
            },
            eventHandler: { [weak self] event in
                await self?.receive(event, from: id)
            }
        )
    }

    func receive(_ event: ConversationSocketEvent, from id: UUID? = nil) {
        if let id, id != socketID { return }
        switch event {
        case .state(let socketState):
            self.socketState = socketState
            switch socketState {
            case .connecting, .reconnecting:
                // There is no end-of-replay frame. Known queue work needs a
                // complete baseline before a retained row can change or the
                // phone can transfer its next message.
                if id != nil {
                    awaitingQueueSnapshot = !queuedMessages.isEmpty || !hostQueuedMessages.isEmpty
                        || queueChange?.isInFlight == true
                        || (state?.phase == "working" && state?.offeredHostQueueTiming != nil)
                }
            case .open:
                connectionError = nil
                if !awaitingQueueSnapshot, !queuedMessages.isEmpty, let socket {
                    // A device message may have been queued after the
                    // upgrade request was already sent.
                    awaitingQueueSnapshot = true
                    Task { try? await socket.send(.resume(generation: nil, afterRevision: nil)) }
                }
                if !awaitingQueueSnapshot { replayRetainedOperations() }
            case .idle, .stopped:
                break
            }
        case .failure(let message):
            connectionError = message
        case .message(let message):
            apply(message)
        case .degraded(let diagnostics):
            decodeDiagnostics = decodeDiagnostics + diagnostics
            LinkTrace.shared.mark("conversation-degraded")
        }
        reconcileQueuedItems()
        // Any of these may be what lets the oldest queued message go: the
        // socket reopening, the host reporting it is ready, or the previous
        // send reaching the transcript.
        flushQueuedMessages()
    }

    private func apply(_ message: ConversationServerMessage) {
        switch message {
        case .snapshot(let snapshot):
            let confirmsQueue = awaitingQueueSnapshot
            awaitingQueueSnapshot = false
            resyncRequestedAtRevision = nil
            let epochChanged = operationEpoch != nil && operationEpoch != snapshot.operationEpoch
            if epochChanged || (generation != nil && generation != snapshot.generation) {
                queueChange = nil
                acceptedQueueChanges = [:]
            }
            generation = snapshot.generation
            revision = snapshot.revision
            operationEpoch = snapshot.operationEpoch
            transcript.replaceAll(snapshot.items)
            _ = transcript.evict(maximumItems: maximumItems, maximumBytes: maximumBytes)
            renderedEnd = transcript.count
            state = snapshot.state
            pruneSettledResolveAttempts()
            serverHasMoreBefore = snapshot.hasMoreBefore
            if epochChanged || snapshot.reason == "operation_epoch" {
                markSendingOperationsForManualReview(reason: "The gateway operation record changed; review before retrying.")
            }
            mergeAcceptedOperations(with: snapshot.items)
            mergeOptimisticItems()
            // A snapshot replaces the transcript, so it is the one change
            // recorded as a whole cache rather than a journal entry.
            needsCompaction = true
            publishImmediately()
            flushPersistence()
            updateSocketPosition()
            if confirmsQueue && socketState == .open { replayRetainedOperations() }
        case .itemsUpserted(let messageGeneration, let messageRevision, let upserts):
            guard acceptNextMutation(messageGeneration, revision: messageRevision) else { return }
            upsert(upserts)
            revision = messageRevision
            if mergeAcceptedOperations(with: upserts) { persistNow() } else { schedulePersist() }
            if upserts.contains(where: { $0.queueDelivery != nil }) { publishImmediately() }
            else { schedulePublish() }
            updateSocketPosition()
        case .itemsRemoved(let messageGeneration, let messageRevision, let ids):
            guard acceptNextMutation(messageGeneration, revision: messageRevision) else { return }
            removeItems(Set(ids))
            revision = messageRevision
            schedulePersist()
            schedulePublish()
            updateSocketPosition()
        case .stateChanged(let messageGeneration, let messageRevision, let changedState):
            guard generation == messageGeneration else {
                requestResync()
                return
            }
            guard messageRevision >= revision else { return }
            if messageRevision > revision &+ 1 {
                // Tier-two overflow sends current state at a later revision.
                // Keep the useful availability state, but do not advance past
                // item mutations we have not applied; ask the Hub to replay or
                // snapshot from our last contiguous revision.
                state = changedState
                pruneSettledResolveAttempts()
                requestResync()
                schedulePersist()
                schedulePublish()
                return
            }
            state = changedState
            pruneSettledResolveAttempts()
            if messageRevision > revision {
                revision = messageRevision
                resyncRequestedAtRevision = nil
                updateSocketPosition()
            }
            schedulePersist()
            schedulePublish()
        case .operationResult(let operationID, let status, let itemID, let reason):
            applyOperationResult(operationID: operationID, status: status, itemID: itemID, reason: reason)
        case .historyPage(_, let page, let more):
            let oldFirst = items.first?.id
            let oldRenderedEnd = renderedEnd
            let oldCount = transcript.count
            upsert(page)
            mergeAcceptedOperations(with: page.filter { $0.queueDelivery != nil })
            serverHasMoreBefore = more
            // A history response moves the visible window toward the page.
            // Once full, the old first row remains visible for scroll anchoring.
            renderedEnd = oldCount < maximumRenderedItems
                ? transcript.count
                : min(transcript.count, oldRenderedEnd)
            prependAnchor = oldFirst
            publishImmediately()
            persistNow()
        case .error(_, let message):
            connectionError = message
        }
    }

    private func acceptNextMutation(_ messageGeneration: String, revision messageRevision: UInt64) -> Bool {
        guard generation == messageGeneration else {
            requestResync()
            return false
        }
        guard messageRevision > revision else { return false }
        guard messageRevision == revision &+ 1 else {
            requestResync()
            return false
        }
        resyncRequestedAtRevision = nil
        return true
    }

    private func requestResync() {
        guard resyncRequestedAtRevision != revision else { return }
        resyncRequestedAtRevision = revision
        let generation = generation
        let revision = revision
        Task {
            do {
                try await socket?.send(.resume(generation: generation, afterRevision: revision))
            } catch let error as ConversationSocketError where error == .notConnected {
                // Reconnect already carries the same contiguous position on
                // the upgrade URL, so no extra retry is needed here.
            } catch {
                connectionError = error.localizedDescription
            }
        }
    }

    private func updateSocketPosition() {
        guard let socket else { return }
        let position = resumePosition
        Task { await socket.updateResumePosition(position) }
    }
}
