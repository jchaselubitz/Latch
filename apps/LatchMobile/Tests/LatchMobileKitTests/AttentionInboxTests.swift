import XCTest

@testable import LatchMobileKit

/// The inbox and the alert open flow, against the shared example documents.
@MainActor
final class AttentionInboxTests: XCTestCase {
    private static let session = "ses_19c2a4f1b80a1f30"
    private static let incidentID = "inc_3b1f0c9d5e7a42b8a1c4d6e8f0a2b4c6"
    private static var incidentPath: String { "/v2/attention/\(incidentID)" }

    private var alerts = FakeAlertCenter()

    override func setUp() async throws {
        StubProtocol.reset()
        alerts = FakeAlertCenter()
        StubProtocol.stub(path: "/v2/capabilities", body: Self.capabilities())
        StubProtocol.stub(path: "/v2/sessions", body: try Self.fixture("remote-session-list"))
        StubProtocol.stub(path: "/v2/attention", body: try Self.fixture("list"))
        StubProtocol.stub(path: "/v2/attention/preferences", body: try Self.fixture("preferences"))
        StubProtocol.stub(path: Self.incidentPath, body: try Self.fixture("incident-needs-input"))
    }

    // MARK: - Watchdog health

    func testHealthWarningsFollowTheWatchdogReport() {
        func warnings(_ running: Bool, _ refused: Int) -> [String] {
            AttentionText.healthWarnings(AttentionHealth(ownerRunning: running, refusedOpen: refused, openLimit: 256))
        }
        XCTAssertEqual(warnings(true, 0), [])
        XCTAssertEqual(AttentionText.healthWarnings(nil), [])
        XCTAssertEqual(warnings(false, 0), [
            "No Latch watchdog is running on your Mac: these incidents are as last recorded and new blockers are not being detected."
        ])
        XCTAssertEqual(warnings(true, 1), [
            "1 blocker was not recorded: the limit of 256 open incidents was reached."
        ])
        XCTAssertEqual(warnings(true, 3), [
            "3 blockers were not recorded: the limit of 256 open incidents was reached."
        ])
        let both = warnings(false, 2)
        XCTAssertEqual(both.count, 2)
        XCTAssertTrue(both[0].hasPrefix("No Latch watchdog"))
        XCTAssertTrue(both[1].hasPrefix("2 blockers were not recorded"))
    }

    func testTheModelCarriesHealthFromTheListAndClearsIt() async throws {
        let base = try Self.fixture("list")
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(base.utf8)) as? [String: Any])
        var withHealth = json
        withHealth["health"] = ["ownerRunning": false, "refusedOpen": 1, "openLimit": 64]
        StubProtocol.stub(
            path: "/v2/attention",
            body: String(decoding: try JSONSerialization.data(withJSONObject: withHealth), as: UTF8.self)
        )
        let model = await linkedModel()
        XCTAssertEqual(model.attentionWarnings.count, 2)

        var without = json
        without["health"] = nil
        StubProtocol.stub(
            path: "/v2/attention",
            body: String(decoding: try JSONSerialization.data(withJSONObject: without), as: UTF8.self)
        )
        await model.refreshAttention()
        XCTAssertNil(model.attentionHealth)
        XCTAssertEqual(model.attentionWarnings, [])
    }

    // MARK: - Reading

    func testTheInboxAndRowsComeFromTheExampleDocuments() async throws {
        let model = await linkedModel()

        XCTAssertTrue(model.advertisesAttention)
        XCTAssertEqual(model.attentionIncidents.map(\.incidentId), [Self.incidentID])
        XCTAssertEqual(model.attentionCount, 1)
        XCTAssertEqual(model.attentionUnwatchedCount, 1)
        let row = try XCTUnwrap(model.sessions.first)
        XCTAssertEqual(row.attention?.incidentId, Self.incidentID)
        let opened = try XCTUnwrap(AttentionText.date("2026-12-14T12:00:02Z"))
        XCTAssertEqual(
            model.attentionLine(for: row, now: opened.addingTimeInterval(185)),
            "Waiting for directory trust · 3 min · Use the terminal on your Mac"
        )
        let request = try XCTUnwrap(StubProtocol.requestQueries.first { $0.0 == "/v2/attention" })
        XCTAssertEqual(request.1, "status=open")
    }

    func testARowUsesTheSessionListSummaryUntilTheInboxAnswers() async throws {
        StubProtocol.stub(path: "/v2/attention", status: 500, body: #"{"error":"store"}"#)
        let model = await linkedModel()
        let row = try XCTUnwrap(model.sessions.first)

        XCTAssertFalse(model.attentionLoaded)
        XCTAssertNotNil(model.attentionError)
        XCTAssertTrue(try XCTUnwrap(model.attentionLine(for: row)).hasPrefix("Waiting for directory trust"))
    }

    func testAMacThatDoesNotRecordIncidentsIsNeverAsked() async throws {
        StubProtocol.stub(path: "/v2/capabilities", body: Self.capabilities(attention: false))
        let model = await linkedModel()

        XCTAssertFalse(model.advertisesAttention)
        XCTAssertNil(model.attentionLine(for: try XCTUnwrap(model.sessions.first)))
        XCTAssertFalse(StubProtocol.requests.contains { $0.path.hasPrefix("/v2/attention") })
        XCTAssertFalse(model.canManageAttention)
    }

    func testEveryExampleSentenceAndAnUnknownCodeRead() {
        XCTAssertEqual(AttentionText.reason(.unknown), "Needs attention")
        XCTAssertEqual(AttentionText.suggestion(.openTerminal, permission: .observe), "Use the terminal on your Mac")
        XCTAssertEqual(AttentionText.suggestion(.openConversation, permission: .observe), "Reply on your Mac")
        XCTAssertEqual(AttentionText.suggestion(.openConversation, permission: .interact), "Open conversation")
        XCTAssertNotNil(AttentionText.date("2026-12-14T12:00:02.123456789Z"))
        XCTAssertNil(AttentionText.date("yesterday"))
    }

    func testAGapReplacesWhatIsHeld() async throws {
        let model = await linkedModel()
        let gap = try Self.fixture("snapshot-gap").replacingOccurrences(of: Self.incidentID, with: "inc_new")
        StubProtocol.stub(path: "/v2/attention/events", body: gap)
        alerts.deliver(DeliveredAlert(identifier: "a", incidentID: Self.incidentID))

        try await model.pollAttentionEvents(waitSeconds: 0)

        XCTAssertEqual(model.attentionIncidents.map(\.incidentId), ["inc_new"])
        XCTAssertEqual(alerts.removed, ["a"])
        let query = try XCTUnwrap(StubProtocol.requestQueries.last { $0.0 == "/v2/attention/events" }?.1)
        XCTAssertTrue(query.contains("after=5f1c9a0b7d3e4c21:41"), query)
    }

    func testAnEventRereadsTheList() async throws {
        let model = await linkedModel()
        StubProtocol.stub(path: "/v2/attention/events", body: try Self.fixture("snapshot-events"))
        StubProtocol.stub(path: "/v2/attention", body: Self.emptyList)

        try await model.pollAttentionEvents(waitSeconds: 0)

        XCTAssertTrue(model.attentionIncidents.isEmpty)
    }

    // MARK: - Stale alerts

    func testOnlyResolvedIncidentAlertsAreRemoved() {
        let delivered = [
            DeliveredAlert(identifier: "open", incidentID: "inc_open"),
            DeliveredAlert(identifier: "gone", incidentID: "inc_gone"),
            // Not opened by the extension: the collapse id names the incident.
            DeliveredAlert(identifier: "inc_unopened", incidentID: nil),
            DeliveredAlert(identifier: "completion", incidentID: nil)
        ]
        XCTAssertEqual(
            DeliveredAlert.stale(delivered, openIncidentIDs: ["inc_open"]),
            ["gone", "inc_unopened"]
        )
    }

    func testARecheckRemovesAlertsThatResolvedWhileAway() async throws {
        alerts.deliver(DeliveredAlert(identifier: "kept", incidentID: Self.incidentID))
        alerts.deliver(DeliveredAlert(identifier: "gone", incidentID: "inc_resolved"))

        _ = await linkedModel()

        XCTAssertEqual(alerts.removed, ["gone"])
    }

    func testAFailedReadRemovesNothing() async throws {
        StubProtocol.stub(path: "/v2/attention", status: 503, body: #"{"error":"attention_unavailable"}"#)
        alerts.deliver(DeliveredAlert(identifier: "kept", incidentID: "inc_resolved"))

        _ = await linkedModel()

        XCTAssertEqual(alerts.removed, [])
    }

    // MARK: - Opening

    func testALiveIncidentOpensItsSessionWithoutANote() async throws {
        let model = await linkedModel()

        await model.openAttention(sessionID: Self.session, incidentID: Self.incidentID)

        XCTAssertNil(model.attentionNotice)
        XCTAssertEqual(model.takeRequestedSession()?.id, Self.session)
        XCTAssertTrue(StubProtocol.requests.contains { $0.path == Self.incidentPath })
    }

    func testAResolvedIncidentOpensTheSessionAsCleared() async throws {
        StubProtocol.stub(path: Self.incidentPath, body: try Self.fixture("incident-resolved"))
        StubProtocol.stub(path: "/v2/attention", body: Self.emptyList)
        let model = await linkedModel()

        await model.openAttention(sessionID: Self.session, incidentID: Self.incidentID)

        XCTAssertEqual(model.attentionNotice, AttentionNotice(kind: .cleared, sessionID: Self.session))
        XCTAssertEqual(model.takeRequestedSession()?.id, Self.session)
    }

    func testAnIncidentTheMacNoLongerHoldsIsCleared() async throws {
        StubProtocol.stub(path: Self.incidentPath, status: 404, body: #"{"error":"incident_not_found"}"#)
        let model = await linkedModel()

        await model.openAttention(sessionID: Self.session, incidentID: Self.incidentID)

        XCTAssertEqual(model.attentionNotice?.kind, .cleared)
    }

    func testAnIncidentThatCannotBeReadClaimsNothing() async throws {
        StubProtocol.stub(path: Self.incidentPath, status: 503, body: #"{"error":"attention_unavailable"}"#)
        let model = await linkedModel()

        await model.openAttention(sessionID: Self.session, incidentID: Self.incidentID)

        XCTAssertEqual(model.attentionNotice?.kind, .unverified)
        XCTAssertNotNil(model.takeRequestedSession())
    }

    func testRevokedAccessExplainsAndOpensNothing() async throws {
        let model = await linkedModel()
        StubProtocol.stub(path: "/v2/sessions", status: 401, body: #"{"error":"unauthorized"}"#)

        await model.openAttention(sessionID: Self.session, incidentID: Self.incidentID)

        XCTAssertEqual(model.attentionNotice?.kind, .accessRevoked)
        XCTAssertNil(model.requestedSessionID)
        XCTAssertNil(model.pendingAttentionOpen)
    }

    func testAMissingSessionExplainsAndOpensNothing() async throws {
        let model = await linkedModel()

        await model.openAttention(sessionID: "ses_gone", incidentID: Self.incidentID)

        XCTAssertEqual(model.attentionNotice, AttentionNotice(kind: .sessionGone, sessionID: "ses_gone"))
        XCTAssertNil(model.requestedSessionID)
    }

    func testAnAlertThatLaunchedTheAppWaitsForTheLink() async throws {
        let model = makeModel()

        await model.openAttention(sessionID: Self.session, incidentID: Self.incidentID)
        XCTAssertNil(model.requestedSessionID)
        await model.connectPairedDevice(PairedDeviceRecord.test(permission: .observe))
        await model.waitForAttentionOpen()

        XCTAssertEqual(model.requestedSessionID ?? model.quietSessionID, Self.session)
    }

    func testAnAlertOnAnUnpairedPhoneExplains() async throws {
        let model = makeModel()

        await model.openAttention(sessionID: Self.session, incidentID: nil)
        await model.connectPairedDevice(nil)

        XCTAssertEqual(model.attentionNotice?.kind, .accessRevoked)
    }

    func testAnAlertOpenedScreenNeverTakesTheTerminalByItself() async throws {
        let model = await linkedModel(.control)
        model.sessionPresentation = .terminal
        let session = try XCTUnwrap(model.sessions.first)
        XCTAssertEqual(model.screenRoute(for: session), .terminal(autoAttach: true))

        await model.openAttention(sessionID: Self.session, incidentID: nil)
        XCTAssertEqual(model.screenRoute(for: session), .terminal(autoAttach: false))

        // Choosing something directly ends the rule.
        model.selectionChanged(to: nil)
        XCTAssertEqual(model.screenRoute(for: session), .terminal(autoAttach: true))
    }

    func testAFailedReadSaysItIsWaitingAndDismissingItGivesUp() async throws {
        let model = await linkedModel()
        StubProtocol.stub(path: "/v2/sessions", status: 500, body: #"{"error":"store"}"#)

        await model.openAttention(sessionID: Self.session, incidentID: Self.incidentID)
        XCTAssertEqual(model.attentionNotice?.kind, .waitingForMac)
        XCTAssertNotNil(model.pendingAttentionOpen)
        XCTAssertNil(model.requestedSessionID)

        model.dismissAttentionNotice()
        XCTAssertNil(model.pendingAttentionOpen)
    }

    // MARK: - The chat card

    func testAScreenOnlyIncidentIsACardUntilItResolves() async throws {
        let model = await linkedModel(.control)
        let session = try XCTUnwrap(model.sessions.first)

        let card = try XCTUnwrap(model.attentionChatCard(for: session, hubRequestPending: false))
        XCTAssertEqual(card.incidentID, Self.incidentID)
        XCTAssertEqual(card.title, "Waiting for directory trust")
        XCTAssertNil(card.note)
        XCTAssertEqual(card.action, .takeTerminal(enabled: true))

        StubProtocol.stub(path: "/v2/attention", body: Self.emptyList)
        await model.refreshAttention()
        XCTAssertNil(model.attentionChatCard(for: session, hubRequestPending: false))
    }

    func testAHubRequestOrAnUnreadConversationGetsNoSecondCard() async throws {
        let model = await linkedModel(.control)
        let session = try XCTUnwrap(model.sessions.first)

        XCTAssertNil(model.attentionChatCard(for: session, hubRequestPending: true))
        XCTAssertNil(model.attentionChatCard(for: session, hubRequestPending: nil))
    }

    func testAGrantWithoutControlIsSentToTheMac() async throws {
        for permission in [DevicePermission.observe, .interact] {
            let model = await linkedModel(permission)
            let session = try XCTUnwrap(model.sessions.first)
            XCTAssertEqual(
                model.attentionChatCard(for: session, hubRequestPending: false)?.action, .useMac,
                "\(permission)"
            )
            model.unlink()
        }
    }

    func testAnOldIncidentSaysSoAndAnEndedSessionTakesNothing() async throws {
        let model = await linkedModel(.control)
        let listed = try Self.fixture("remote-session-list")
            .replacingOccurrences(of: #""state":\s*"running""#, with: #""state":"exited""#, options: .regularExpression)
        StubProtocol.stub(path: "/v2/sessions", body: listed)
        let ended = try await model.reloadSessions()
        let session = try XCTUnwrap(ended.first)
        XCTAssertFalse(session.isRunning)

        model.suspendAttention()

        let card = try XCTUnwrap(model.attentionChatCard(for: session, hubRequestPending: false))
        XCTAssertEqual(card.note, "From before the connection dropped.")
        XCTAssertEqual(card.action, .viewTerminal(enabled: true))
    }

    // MARK: - Grants

    func testEachGrantGetsOnlyItsControls() async throws {
        let expected: [(DevicePermission, acknowledge: Bool, manage: Bool)] = [
            (.observe, false, false), (.interact, true, false), (.control, true, true)
        ]
        for (permission, acknowledge, manage) in expected {
            let model = await linkedModel(permission)
            XCTAssertEqual(model.attentionIncidents.count, 1, "\(permission) sees incidents")
            XCTAssertEqual(model.canAcknowledgeAttention, acknowledge, "\(permission)")
            XCTAssertEqual(model.canManageAttention, manage, "\(permission)")
            model.unlink()
        }
    }

    func testAWatchOnlyPhoneSendsNoChange() async throws {
        let model = await linkedModel(.observe)
        let incident = try XCTUnwrap(model.attentionIncidents.first)

        await model.acknowledge(incident)
        await model.setAttentionMuted(true, sessionID: Self.session)
        await model.setAttentionNotifies(false, category: .needsInput)
        await model.setCompletionAlertsEnabled(false)

        XCTAssertFalse(StubProtocol.requests.contains { $0.method != "GET" })
    }

    func testMutingAndAcknowledgingUseTheirRoutes() async throws {
        let mutePath = "/v2/attention/sessions/\(Self.session)/mute"
        StubProtocol.stub(method: "PUT", path: mutePath, body: try Self.fixture("preferences"))
        StubProtocol.stub(method: "POST", path: Self.incidentPath + "/acknowledge", body: try Self.fixture("incident-needs-input"))
        let model = await linkedModel(.control)

        await model.setAttentionMuted(true, sessionID: Self.session)
        await model.acknowledge(try XCTUnwrap(model.attentionIncidents.first))

        XCTAssertEqual(StubProtocol.requests.first { $0.path == mutePath }?.body, #"{"muted":true}"#)
        XCTAssertTrue(StubProtocol.requests.contains { $0.path == Self.incidentPath + "/acknowledge" })
    }

    func testACategorySwitchKeepsWhatThisBuildDoesNotKnow() async throws {
        let newer = try Self.fixture("preferences").replacingOccurrences(of: #""rate_limited""#, with: #""disk_full""#)
        StubProtocol.stub(path: "/v2/attention/preferences", body: newer)
        let model = await linkedModel(.control)

        await model.setAttentionNotifies(false, category: .needsInput)

        let body = try XCTUnwrap(StubProtocol.requests.first { $0.method == "PUT" }?.body)
        let written = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any])
        XCTAssertEqual(written["mutedCategories"] as? [String], ["disk_full", "needs_input"])
        XCTAssertEqual((written["explicitWatches"] as? [[String: String]])?.first?["agent"], "codex")
    }

    func testCompletionAlertsUseTheHostPreferenceAndDedicatedRoute() async throws {
        let preferencesPath = "/v2/attention/preferences"
        let completionPath = preferencesPath + "/completion-alerts"
        let legacy = try Self.fixture("preferences")
        let model = await linkedModel(.control)
        XCTAssertNil(model.attentionPreferences?.completionAlertsEnabled)
        await model.setCompletionAlertsEnabled(false)
        XCTAssertFalse(StubProtocol.requests.contains { $0.path == completionPath })

        StubProtocol.stub(path: preferencesPath, body: "{\"completionAlertsEnabled\":true," + legacy.dropFirst())
        StubProtocol.stub(method: "PUT", path: completionPath,
                          body: "{\"completionAlertsEnabled\":false," + legacy.dropFirst())
        await model.refreshAttentionPreferences()
        XCTAssertEqual(model.attentionPreferences?.completionAlertsEnabled, true)
        await model.setCompletionAlertsEnabled(false)
        XCTAssertEqual(StubProtocol.requests.first { $0.path == completionPath }?.body, #"{"enabled":false}"#)
        XCTAssertEqual(model.attentionPreferences?.completionAlertsEnabled, false)
    }

    func testAnIncidentIDThatCouldNotBeOneNeverReachesAPath() async throws {
        let model = await linkedModel()

        await model.openAttention(sessionID: Self.session, incidentID: "../../sessions")

        XCTAssertEqual(model.attentionNotice?.kind, .unverified)
        XCTAssertFalse(StubProtocol.requests.contains { $0.path.contains("..") })
    }

    // MARK: - Fixtures

    private func linkedModel(_ permission: DevicePermission = .observe) async -> AppModel {
        let model = makeModel()
        await model.connectPairedDevice(PairedDeviceRecord.test(permission: permission))
        await model.waitForAttention()
        return model
    }

    private func makeModel() -> AppModel {
        let model = makePairedModel(
            presentationStore: MemorySessionPresentationStore(),
            newSessionFolderStore: MemoryNewSessionFolderStore(),
            authenticator: nil,
            loadsSavedChatCatalog: false,
            deliveredAlerts: alerts,
            watchesAttention: false
        )
        addTeardownBlock { await model.unlink() }
        return model
    }

    private static func fixture(_ name: String) throws -> String {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        return try String(contentsOf: root.appendingPathComponent("fixtures/attention/v1/\(name).json"), encoding: .utf8)
    }

    private static let emptyList = """
    {"schema":"latch.attention.list/1","protocolVersion":1,"incidents":[],"asOf":"5f1c9a0b7d3e4c21:44",
     "coverage":[],"capacity":{"watched":0,"limit":64,"dropped":0}}
    """

    private static func capabilities(attention: Bool = true) -> String {
        gatewayCapabilitiesJSON(
            endpoints: creationEndpoints + #","stopSession":true,"savedChats":false,"savedChatResume":false"#,
            features: #""exclusiveTerminal":true"# + (attention ? #","attention":1"# : "")
        )
    }
}

private extension AppModel {
    /// Discovery runs in its own task after the link is ready. It ends by
    /// reading the preferences, or the inbox's failure, or by listing the
    /// sessions of a Mac that records no incidents.
    func waitForAttention() async {
        for _ in 0..<200 {
            if attentionPreferences != nil || attentionError != nil { return }
            if case .linked = linkState, !advertisesAttention, !sessions.isEmpty { return }
            try? await Task.sleep(for: .milliseconds(10))
        }
    }

    func waitForAttentionOpen() async {
        for _ in 0..<200 where pendingAttentionOpen != nil {
            try? await Task.sleep(for: .milliseconds(10))
        }
    }
}

private final class FakeAlertCenter: DeliveredAlertCenter, @unchecked Sendable {
    private let lock = NSLock()
    private var delivered: [DeliveredAlert] = []
    private var removedIdentifiers: [String] = []

    func deliver(_ alert: DeliveredAlert) { lock.withLock { delivered.append(alert) } }
    var removed: [String] { lock.withLock { removedIdentifiers } }

    func deliveredAlerts() async -> [DeliveredAlert] { lock.withLock { delivered } }

    func removeDeliveredAlerts(identifiers: [String]) async {
        lock.withLock {
            removedIdentifiers += identifiers
            delivered.removeAll { identifiers.contains($0.identifier) }
        }
    }
}
