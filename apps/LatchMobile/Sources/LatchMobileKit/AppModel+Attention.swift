import Foundation

/// An alert or inbox row the person opened, held until it can be checked.
struct PendingAttentionOpen: Equatable {
    let sessionID: String
    let incidentID: String?
    /// The Mac the alert came from. Nil means whichever is linked.
    var macPublicKey: String?
    let token: Int
}

// MARK: - Attention

extension AppModel {
    /// Seconds one events request waits on the Mac for news.
    static let attentionPollSeconds = 25

    /// Whether the linked Mac records attention incidents. While the link
    /// recovers, what it last said still holds for what is on screen.
    public var advertisesAttention: Bool {
        linkState.cachedCapabilities?.features.attention == LatchAttentionContract.schemaVersion
    }

    /// Whether this phone may say it is looking at an incident.
    public var canAcknowledgeAttention: Bool {
        advertisesAttention && pairedDevice?.permission.permits(.interact) == true
    }

    /// Whether this phone may change what the owner is alerted about.
    public var canManageAttention: Bool {
        advertisesAttention && pairedDevice?.permission.permits(.control) == true
    }

    /// The grant the inbox words its suggestions for.
    public var attentionPermission: DevicePermission? { pairedDevice?.permission }

    /// The most urgent open incident of a session, from the inbox.
    public func incident(forSession sessionID: String) -> AttentionIncident? {
        attentionIncidents.first { $0.sessionRef == sessionID }
    }

    /// The status line for a session row, which replaces its phase badge: from
    /// the inbox once it has been read, from the session list until then.
    public func attentionLine(for session: SessionSummary, now: Date = Date()) -> String? {
        guard advertisesAttention else { return nil }
        if attentionLoaded {
            return incident(forSession: session.id)?.statusLine(permission: pairedDevice?.permission, now: now)
        }
        return session.attention?.statusLine(now: now)
    }

    /// How many open incidents ask for something. `waiting` is status only.
    public var attentionCount: Int {
        attentionIncidents.count { $0.urgency != .waiting }
    }

    public func isAttentionMuted(sessionID: String) -> Bool {
        attentionPreferences?.mutedSessions.contains(sessionID) == true
    }

    // MARK: Reading

    /// Re-reads the open incidents and takes down the delivered alerts of
    /// those that resolved while this phone was not looking.
    public func refreshAttention() async {
        guard advertisesAttention, linkState.isUsable, let gateway else { return }
        attentionReadGeneration &+= 1
        let read = attentionReadGeneration
        // Read before the list, so an alert that lands in between survives.
        let delivered = await deliveredAlerts?.deliveredAlerts() ?? []
        do {
            let list = try await gateway.attentionList()
            guard read == attentionReadGeneration, self.gateway === gateway else { return }
            attentionCursor = list.asOf
            await apply(list, delivered: delivered)
        } catch {
            guard read == attentionReadGeneration, self.gateway === gateway else { return }
            attentionError = (error as? LatchError)?.message ?? error.localizedDescription
        }
    }

    private func apply(_ list: AttentionList, delivered: [DeliveredAlert]) async {
        attentionIncidents = list.incidents
            .filter { $0.status == .open }
            .sorted(by: AttentionIncident.inboxOrder)
        attentionUnwatchedCount = list.capacity.dropped
        attentionHealth = list.health
        attentionLoaded = true
        attentionStale = false
        attentionError = nil
        let stale = DeliveredAlert.stale(
            delivered,
            openIncidentIDs: Set(attentionIncidents.map(\.incidentId)),
            macPublicKey: macPublicKey,
            hasOtherMacs: hasOtherPairedMacs
        )
        if !stale.isEmpty { await deliveredAlerts?.removeDeliveredAlerts(identifiers: stale) }
    }

    /// Takes one incident the Mac just answered with.
    private func upsert(_ incident: AttentionIncident) {
        attentionIncidents.removeAll { $0.incidentId == incident.incidentId }
        if incident.status == .open {
            attentionIncidents.append(incident)
            attentionIncidents.sort(by: AttentionIncident.inboxOrder)
        }
    }

    public func refreshAttentionPreferences() async {
        guard advertisesAttention, linkState.isUsable, let gateway else { return }
        guard let preferences = try? await gateway.attentionPreferences(), self.gateway === gateway else { return }
        attentionPreferences = preferences
    }

    /// One wait for news. Events do not carry whole incidents, so any event
    /// re-reads the list; a gap brings its own snapshot, which replaces what
    /// is held.
    func pollAttentionEvents(waitSeconds: Int) async throws {
        guard let gateway, let cursor = attentionCursor else {
            await refreshAttention()
            if attentionCursor == nil { throw LatchError.transport("The attention inbox could not be read.") }
            return
        }
        let delivered = await deliveredAlerts?.deliveredAlerts() ?? []
        let response = try await gateway.attentionEvents(after: cursor, waitSeconds: waitSeconds)
        guard self.gateway === gateway, !Task.isCancelled else { return }
        switch response {
        case .events(let page):
            attentionCursor = page.cursor
            if !page.events.isEmpty { await refreshAttention() }
        case .gap(let gap):
            attentionReadGeneration &+= 1
            attentionCursor = gap.snapshot.asOf
            // `delivered` predates a request that may have waited a while;
            // older is still safe, only ever removing less.
            await apply(gap.snapshot, delivered: delivered)
        }
    }

    // MARK: Lifecycle

    /// Recheck on every new link: after a reconnect or a return to the front.
    func attentionDidLink() async {
        guard advertisesAttention else {
            clearAttention()
            return
        }
        await refreshAttention()
        await refreshAttentionPreferences()
        startAttentionWatch()
    }

    func startAttentionWatch() {
        attentionWatch?.cancel()
        attentionWatch = nil
        guard watchesAttention, advertisesAttention, let gateway else { return }
        attentionWatch = Task { [weak self, weak gateway] in
            while !Task.isCancelled {
                guard let self, let gateway, self.gateway === gateway, self.linkState.isUsable else { return }
                let started = ContinuousClock.now
                do {
                    try await self.pollAttentionEvents(waitSeconds: Self.attentionPollSeconds)
                    // A Mac that answers at once must not be asked in a spin.
                    if ContinuousClock.now - started < .seconds(1) {
                        try await Task.sleep(for: .seconds(2))
                    }
                } catch is CancellationError {
                    return
                } catch {
                    try? await Task.sleep(for: .seconds(5))
                }
            }
        }
    }

    /// The link dropped: what is held stays readable, marked as old.
    func suspendAttention() {
        attentionWatch?.cancel()
        attentionWatch = nil
        attentionReadGeneration &+= 1
        attentionStale = attentionLoaded
    }

    /// Forgets the incidents: the pairing is gone, or the Mac stopped
    /// recording them.
    func clearAttention() {
        suspendAttention()
        attentionIncidents = []
        attentionPreferences = nil
        attentionUnwatchedCount = 0
        attentionHealth = nil
        attentionCursor = nil
        attentionLoaded = false
        attentionStale = false
        attentionError = nil
    }

    // MARK: Controls

    public func acknowledge(_ incident: AttentionIncident) async {
        guard canAcknowledgeAttention, linkState.isUsable, let gateway else { return }
        do {
            let answered = try await gateway.acknowledgeAttention(incidentID: incident.incidentId)
            guard self.gateway === gateway else { return }
            upsert(answered)
        } catch {
            attentionError = (error as? LatchError)?.message ?? error.localizedDescription
        }
    }

    /// Stops or restores alerts for one session. Muted incidents stay open
    /// and listed.
    public func setAttentionMuted(_ muted: Bool, sessionID: String) async {
        await changeAttentionPreferences { try await $0.setAttentionMute(sessionID: sessionID, muted: muted) }
    }

    public func setAttentionNotifies(_ notifies: Bool, category: AttentionCategory) async {
        await changeAttentionPreferences { try await $0.setAttentionCategory(category, muted: !notifies) }
    }

    public func setCompletionAlertsEnabled(_ enabled: Bool) async {
        guard attentionPreferences?.completionAlertsEnabled != nil else { return }
        await changeAttentionPreferences { try await $0.setCompletionAlertsEnabled(enabled) }
    }

    private func changeAttentionPreferences(
        _ change: (LatchGateway) async throws -> AttentionPreferences
    ) async {
        guard canManageAttention, linkState.isUsable, let gateway else { return }
        do {
            let stored = try await change(gateway)
            guard self.gateway === gateway else { return }
            attentionPreferences = stored
            await refreshAttention()
        } catch {
            attentionError = (error as? LatchError)?.message ?? error.localizedDescription
        }
    }

    // MARK: Opening

    /// The person tapped an alert or an inbox row. Nothing the alert said is
    /// acted on: the session list and the incident are read again first, and
    /// the screen that follows offers only what that fresh state allows. It
    /// never takes the session's terminal by itself.
    ///
    /// An alert from a Mac that is not the linked one waits: the app switches
    /// to that Mac, and it opens after the discovery that follows.
    public func openAttention(sessionID: String, incidentID: String?, macPublicKey: String? = nil) async {
        guard SessionDeepLink.url(forSession: sessionID) != nil else { return }
        attentionNotice = nil
        attentionOpenToken &+= 1
        pendingAttentionOpen = PendingAttentionOpen(
            sessionID: sessionID, incidentID: incidentID, macPublicKey: macPublicKey, token: attentionOpenToken
        )
        guard macPublicKey == nil || macPublicKey == self.macPublicKey else { return }
        switch linkState {
        case .revoked, .pairingRequired:
            failPendingAttentionOpen(.accessRevoked)
        case .macOffline:
            attentionNotice = AttentionNotice(kind: .waitingForMac, sessionID: sessionID)
        default:
            await resolvePendingAttentionOpen()
        }
    }

    /// The alert came from a Mac this phone is no longer paired with.
    public func refuseAttentionOpen(sessionID: String) {
        pendingAttentionOpen = nil
        attentionNotice = AttentionNotice(kind: .accessRevoked, sessionID: sessionID)
    }

    /// Dismissing "waiting" also gives up the open it was waiting to make.
    public func dismissAttentionNotice() {
        if attentionNotice?.kind == .waitingForMac { pendingAttentionOpen = nil }
        attentionNotice = nil
    }

    /// The view moved on to something the person chose directly, so the
    /// no-attach rule of the alert-opened screen ends with it, and an open
    /// still waiting must not pull them away later.
    public func selectionChanged(to sessionID: String?) {
        if sessionID != quietSessionID { quietSessionID = nil }
        guard let sessionID, let pending = pendingAttentionOpen, pending.sessionID != sessionID else { return }
        pendingAttentionOpen = nil
        if attentionNotice?.kind == .waitingForMac { attentionNotice = nil }
    }

    /// Where a session opened from an alert or the inbox lands, and any other
    /// session's usual route.
    public func screenRoute(for session: SessionSummary) -> SessionRoute {
        let route = route(for: session)
        guard session.id == quietSessionID, case .terminal = route else { return route }
        return .terminal(autoAttach: false)
    }

    func failPendingAttentionOpen(_ kind: AttentionNotice.Kind) {
        guard let pending = pendingAttentionOpen else { return }
        pendingAttentionOpen = nil
        attentionNotice = AttentionNotice(kind: kind, sessionID: pending.sessionID)
    }

    /// Runs when the link can answer: at once, or after the discovery that
    /// follows a cold launch or a reconnect.
    func resolvePendingAttentionOpen() async {
        guard let pending = pendingAttentionOpen, linkState.isUsable, let gateway,
              pending.macPublicKey == nil || pending.macPublicKey == macPublicKey else { return }
        func isCurrent() -> Bool {
            pendingAttentionOpen?.token == pending.token && self.gateway === gateway && linkState.isUsable
        }
        let listed: [SessionSummary]
        do {
            listed = try await reloadSessions()
        } catch {
            guard isCurrent() else { return }
            if error as? LatchError == .unauthorized {
                failPendingAttentionOpen(.accessRevoked)
            } else {
                // Still pending; the next discovery tries again.
                attentionNotice = AttentionNotice(kind: .waitingForMac, sessionID: pending.sessionID)
            }
            return
        }
        guard isCurrent() else { return }
        guard listed.contains(where: { $0.id == pending.sessionID }) else {
            failPendingAttentionOpen(.sessionGone)
            return
        }

        var notice: AttentionNotice.Kind?
        if let incidentID = pending.incidentID {
            notice = .unverified
            if advertisesAttention, LatchGateway.isIncidentID(incidentID) {
                do {
                    let incident = try await gateway.attentionIncident(id: incidentID)
                    guard isCurrent() else { return }
                    upsert(incident)
                    notice = incident.status == .resolved ? .cleared : nil
                } catch LatchError.http(status: 404, path: _, reason: _) {
                    // Pruned or cleared from the record: it is not open.
                    guard isCurrent() else { return }
                    attentionIncidents.removeAll { $0.incidentId == incidentID }
                    notice = .cleared
                } catch {
                    guard isCurrent() else { return }
                    if error as? LatchError == .unauthorized {
                        failPendingAttentionOpen(.accessRevoked)
                        return
                    }
                }
            }
        }

        pendingAttentionOpen = nil
        attentionNotice = notice.map { AttentionNotice(kind: $0, sessionID: pending.sessionID) }
        quietSessionID = pending.sessionID
        requestedSessionError = nil
        requestedSessionID = pending.sessionID
        if notice == .cleared { await refreshAttention() }
    }
}
