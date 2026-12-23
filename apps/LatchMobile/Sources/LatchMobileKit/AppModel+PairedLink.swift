import Foundation

// MARK: - PairedLink

extension AppModel {
    /// The pinned key of the Mac this model is on, whatever its link is doing.
    public var macPublicKey: String? { pairedDevice?.mac.publicKey }

    /// Forgets the computer and everything fetched from it.
    public func unlink() {
        setConversationWriteAccess(false)
        releaseLink()
        pairedDevice = nil
        linkState = .unlinked
    }

    /// Leaves the current Mac for another this phone is paired with. At once
    /// nothing of the first is on screen or reachable; `connectPairedDevice`
    /// then makes the new link.
    ///
    /// Unlike `unlink`, this is not a loss of access. Unsent messages stay in
    /// each conversation's storage and are there on return.
    public func prepareToSwitch(to record: PairedDeviceRecord) {
        guard let current = pairedDevice, current.mac.publicKey != record.mac.publicKey else { return }
        let opening = pendingAttentionOpen.flatMap { $0.macPublicKey == record.mac.publicKey ? $0 : nil }
        releaseLink()
        pendingAttentionOpen = opening
        guard record.isActive else {
            pairedDevice = nil
            linkState = .unlinked
            return
        }
        pairedDevice = record
        linkState = .connecting
    }

    /// Closes the link and drops what it supplied.
    private func releaseLink() {
        coordinatorObservation?.cancel()
        coordinatorObservation = nil
        // Queued like a suspension, so the next link starts after this one is
        // down and is never stopped by it.
        let coordinator = self.coordinator
        let previous = pendingSuspension
        pendingSuspension = Task {
            await previous?.value
            await coordinator.stop()
        }
        if let gateway { Task { await gateway.stopTransport() } }
        gateway = nil
        hasPairedLink = false
        pairedConnectionGeneration &+= 1
        discoveredGeneration = 0
        gatewayInstanceID = nil
        linkSnapshot = RemoteLinkSnapshot()
        sessions = []
        savedChatCatalog = nil
        sessionsStale = false
        sessionsError = nil
        highlightedSessionID = nil
        stoppingSessionIDs = []
        clearAttention()
        pendingAttentionOpen = nil
        attentionNotice = nil
        quietSessionID = nil
        conversationStores.values.forEach { $0.stop() }
        conversationStores = [:]
        detachAllTerminals()
        pathReporter.clear()
    }

    /// Establishes the paired route: starts the one link owner for this
    /// record, builds the capability-protected adapter and gateway, and lets
    /// the owner's snapshots drive discovery and every later state.
    public func connectPairedDevice(_ record: PairedDeviceRecord?) async {
        guard let record, record.isActive else {
            // An alert may have launched an app that is no longer paired.
            let unopened = pendingAttentionOpen
            if let record { prepareToSwitch(to: record) }
            if pairedDevice != nil || hasPairedLink { unlink() }
            if let unopened {
                attentionNotice = AttentionNotice(kind: .accessRevoked, sessionID: unopened.sessionID)
            }
            return
        }
        // Keep the paired identity even if the current network route cannot
        // be established. It is the authority to retry on foreground, while
        // the listener and Noise sockets themselves are strictly ephemeral.
        prepareToSwitch(to: record)
        coordinatorObservation?.cancel()
        coordinatorObservation = nil
        linkState = .connecting
        pairedDevice = record
        setConversationWriteAccess(record.permission.permits(.interact))
        gateway = nil
        pairedConnectionGeneration &+= 1
        let generation = pairedConnectionGeneration
        await settleSuspension()
        guard generation == pairedConnectionGeneration else { return }
        await coordinator.setOptions(diagnosticsOptions)
        await coordinator.setProbe { [weak self] in
            await self?.probeGateway() ?? false
        }
        do {
            let provider = CoordinatorChannelProvider(coordinator: coordinator, macPublicKey: record.mac.publicKey)
            let recorder: LinkStageRecorder = { [weak self] sample in
                Task { @MainActor in self?.record(sample) }
            }
            let gateway = try await gatewayFactory(record, provider, recorder)
            guard generation == pairedConnectionGeneration else { return }
            self.gateway = gateway
            hasPairedLink = true
        } catch let error as LatchError {
            guard generation == pairedConnectionGeneration else { return }
            linkState = Self.linkFailure(error)
            return
        } catch let error as RemoteLinkTransportError {
            guard generation == pairedConnectionGeneration else { return }
            linkState = .failed(error.message)
            return
        } catch {
            guard generation == pairedConnectionGeneration else { return }
            linkState = .failed(error.localizedDescription)
            return
        }
        guard generation == pairedConnectionGeneration else { return }
        await coordinator.start(record: record)
        guard generation == pairedConnectionGeneration else { return }
        observeCoordinator()
        // Callers get a settled answer: linked, or a typed reason it is not.
        // Later changes keep arriving through the owner's snapshots.
        await waitUntilSettled()
    }

    /// Applies a permission-only refresh without rebuilding a healthy route.
    ///
    /// The host checks the current local grant on every request, so the saved
    /// record is only the phone UI's projection. Replacing that projection in
    /// place makes a Mac-side terminal toggle visible as soon as it is read
    /// from the control plane, while identity, endpoint, or revocation changes
    /// still take the full reconnect path.
    @discardableResult
    public func applyPairedDeviceRecord(_ record: PairedDeviceRecord?) -> Bool {
        guard hasPairedLink,
              let current = pairedDevice,
              let record,
              record.isActive,
              current.updating(permission: record.permission) == record
        else { return false }
        pairedDevice = record
        setConversationWriteAccess(record.permission.permits(.interact))
        // A downgrade during recovery closes what the lesser grant no longer
        // covers before anything is fetched on the reconnected link.
        if !record.permission.permits(.control) {
            detachAllTerminals()
        }
        return true
    }

    /// Repeats discovery on a usable link, or cuts a backoff short.
    ///
    /// The contract requires discovery before the app resumes application
    /// traffic on a reconnected path; that happens automatically per link
    /// generation. This is the person's "Check again".
    public func rediscover() async {
        guard pairedDevice != nil else { return }
        if linkState.isUsable {
            await discoverOnFreshLink()
        } else {
            await coordinator.retryImmediately()
        }
    }

    /// A real network path change. One immediate attempt through the same
    /// owner: a backoff is cut short, a live link is probed and replaced if
    /// the probe fails. No second retry loop.
    public func networkPathChanged() async {
        guard pairedDevice != nil else { return }
        await coordinator.retryImmediately()
    }

    /// Releases the route before the app is suspended.
    ///
    /// The loopback adapter and its capability die here, the native link is
    /// closed, and conversation sockets stop. The paired record remains so
    /// `resumeAfterSuspension` can make a fresh adapter with a fresh
    /// capability and repeat discovery on foreground.
    public func suspendPairedTransport() {
        guard pairedDevice != nil else { return }
        LinkTrace.shared.mark("app.suspend")
        pairedConnectionGeneration &+= 1
        let coordinator = self.coordinator
        let previous = pendingSuspension
        pendingSuspension = Task {
            await previous?.value
            await coordinator.suspend()
        }
        if let gateway {
            Task { await gateway.stopTransport() }
        }
        gateway = nil
        highlightedSessionID = nil
        pathReporter.clear()
        becomeInterrupted(.interrupted(.suspended, linkState.cachedCapabilities))
    }

    /// Re-establishes the route after suspension: a new adapter and
    /// capability, then the same owner resumes and discovery follows.
    public func reconnectPairedTransport() async {
        guard let pairedDevice else { return }
        await settleSuspension()
        pairedConnectionGeneration &+= 1
        let generation = pairedConnectionGeneration
        do {
            let provider = CoordinatorChannelProvider(
                coordinator: coordinator, macPublicKey: pairedDevice.mac.publicKey
            )
            let recorder: LinkStageRecorder = { [weak self] sample in
                Task { @MainActor in self?.record(sample) }
            }
            let gateway = try await gatewayFactory(pairedDevice, provider, recorder)
            guard generation == pairedConnectionGeneration else { return }
            self.gateway = gateway
            hasPairedLink = true
        } catch {
            guard generation == pairedConnectionGeneration else { return }
            linkState = .failed(error.localizedDescription)
            return
        }
        if coordinatorObservation == nil { observeCoordinator() }
        await coordinator.resume(record: pairedDevice)
    }

    /// Restores a usable route and repeats discovery before any conversation
    /// socket is allowed to resume application traffic.
    public func resumeAfterSuspension() async {
        guard pairedDevice != nil else { return }
        LinkTrace.shared.mark("app.resume.begin")
        defer { LinkTrace.shared.mark("app.resume.end") }
        await settleSuspension()
        LinkTrace.shared.mark("app.resume.suspensionSettled")
        if gateway == nil {
            await reconnectPairedTransport()
        } else {
            await coordinator.retryImmediately()
        }
        // Discovery runs when the owner reports the link ready; conversation
        // sockets resume only once that produced a usable gateway.
        await waitUntilSettled()
        guard case .linked = linkState else { return }
        resumeConversations()
    }

    /// Lets an in-flight suspension finish before the owner is resumed, so
    /// suspend and resume always apply in the order they were requested.
    private func settleSuspension() async {
        if let pendingSuspension {
            await pendingSuspension.value
            if self.pendingSuspension == pendingSuspension { self.pendingSuspension = nil }
        }
    }

    /// Waits for the current attempt to reach a usable or non-retrying state,
    /// bounded so a caller never hangs on a Mac that is offline.
    public func waitUntilSettled(timeout: Duration = .seconds(20)) async {
        let deadline = Date().addingTimeInterval(
            Double(timeout.components.seconds) + Double(timeout.components.attoseconds) / 1e18
        )
        while Date() < deadline {
            switch linkState {
            case .linked, .revoked, .pairingRequired, .incompatible, .failed, .macOffline, .unlinked:
                return
            case .connecting, .interrupted:
                try? await Task.sleep(for: .milliseconds(25))
            }
        }
    }
}
