import XCTest

@testable import LatchMobileKit

/// Moving the one link from one paired Mac to another.
@MainActor
final class MacSwitchingTests: XCTestCase {
    private let studio = PairedDeviceRecord.test(macID: "studio", macKeyByte: "22")
    private let laptop = PairedDeviceRecord.test(macID: "laptop", macKeyByte: "33")

    override func setUp() async throws {
        StubProtocol.reset()
        StubProtocol.stub(path: "/v2/capabilities", body: gatewayCapabilitiesJSON(endpoints: creationEndpoints))
        StubProtocol.stub(path: "/v2/sessions", body: Self.list("ses_studio"))
    }

    private static func list(_ id: String) -> String {
        """
        {"sessions":[{"id":"\(id)","name":"shell","state":"running","cwd":"/Users/person/work",
         "command_label":"zsh","created_at":"2026-09-06T00:00:00Z"}]}
        """
    }

    func testNothingOfTheFirstMacSurvivesTheSwitch() async throws {
        let model = makePairedModel()
        addTeardownBlock { await model.unlink() }
        await model.connectPairedDevice(studio)
        let session = try XCTUnwrap(model.sessions.first)
        XCTAssertNotNil(model.conversationStore(for: session))
        XCTAssertEqual(session.id, "ses_studio")

        StubProtocol.stub(path: "/v2/sessions", body: Self.list("ses_laptop"))
        model.prepareToSwitch(to: laptop)
        XCTAssertEqual(model.linkState, .connecting)
        XCTAssertEqual(model.sessions, [])
        XCTAssertNil(model.gateway)
        XCTAssertTrue(model.conversationStores.isEmpty)
        XCTAssertFalse(model.applyPairedDeviceRecord(laptop), "the app must go on to connect")

        await model.connectPairedDevice(laptop)
        XCTAssertTrue(model.linkState.isUsable)
        await assertSoon { model.sessions.map(\.id) == ["ses_laptop"] }
        XCTAssertEqual(model.macPublicKey, laptop.mac.publicKey)
    }

    func testQuickSwitchesEndOnTheLastMac() async throws {
        let model = makePairedModel()
        addTeardownBlock { await model.unlink() }
        await model.connectPairedDevice(studio)

        async let first: Void = model.connectPairedDevice(laptop)
        async let second: Void = model.connectPairedDevice(studio)
        async let third: Void = model.connectPairedDevice(laptop)
        _ = await (first, second, third)

        await assertSoon { model.linkState.isUsable }
        XCTAssertEqual(model.macPublicKey, laptop.mac.publicKey)
        _ = try await model.coordinator.openedMac(laptop)
    }

    /// The app can be backgrounded before the switch reaches the link owner.
    func testASwitchInterruptedBySuspensionResumesOnTheNewMac() async throws {
        let connector = ScriptedConnector([.connect(.relay), .connect(.relay)])
        let model = makePairedModel(linkConnector: connector)
        addTeardownBlock { await model.unlink() }
        await model.connectPairedDevice(studio)

        model.prepareToSwitch(to: laptop)
        model.suspendPairedTransport()
        await model.resumeAfterSuspension()

        XCTAssertTrue(model.linkState.isUsable)
        await assertRefused { try await model.coordinator.openGatewayChannel(toMac: self.studio.mac.publicKey) }
        _ = try await model.coordinator.openGatewayChannel(toMac: laptop.mac.publicKey)
    }

    /// A request still in flight for the first Mac must not reach the second.
    func testAChannelForTheOtherMacIsRefused() async throws {
        let coordinator = RemoteLinkCoordinator(connector: ScriptedConnector([.connect(.local), .connect(.local)]))
        let old = CoordinatorChannelProvider(coordinator: coordinator, macPublicKey: studio.mac.publicKey)
        await coordinator.start(record: studio)
        _ = try await old.openGatewayChannel()

        await coordinator.start(record: laptop)
        await assertRefused { try await old.openGatewayChannel() }
        await coordinator.stop()
    }

    func testAnOvertakenStartDoesNotRun() async throws {
        let connector = ScriptedConnector([.connect(.local), .connect(.local), .connect(.local)])
        let coordinator = RemoteLinkCoordinator(connector: connector)
        await coordinator.start(record: studio)
        _ = try await coordinator.openGatewayChannel()

        async let start: Void = coordinator.start(record: laptop)
        async let suspend: Void = coordinator.suspend()
        _ = await (start, suspend)
        await coordinator.suspend()
        try await Task.sleep(for: .milliseconds(50))
        let state = await coordinator.current.state
        XCTAssertEqual(state, .suspended)
        XCTAssertTrue(connector.connections.allSatisfy(\.isClosed), "no link may outlive the suspension")
    }

    func testAnAlertFromTheOtherMacOpensAfterTheSwitch() async throws {
        let model = makePairedModel()
        addTeardownBlock { await model.unlink() }
        await model.connectPairedDevice(studio)

        // The alert's session is not looked for on the linked Mac.
        await model.openAttention(sessionID: "ses_laptop", incidentID: nil, macPublicKey: laptop.mac.publicKey)
        XCTAssertNil(model.attentionNotice)
        XCTAssertNil(model.requestedSessionID)

        StubProtocol.stub(path: "/v2/sessions", body: Self.list("ses_laptop"))
        model.prepareToSwitch(to: laptop)
        await model.connectPairedDevice(laptop)
        await assertSoon { model.requestedSessionID == "ses_laptop" }
        XCTAssertEqual(model.takeRequestedSession()?.id, "ses_laptop")
    }

    func testALinkedSessionCanBeLookedForOnAnotherMac() async throws {
        let model = makePairedModel()
        addTeardownBlock { await model.unlink() }
        await model.connectPairedDevice(studio)
        await model.requestSession(id: "ses_laptop")
        XCTAssertEqual(model.missingSessionID, "ses_laptop")

        StubProtocol.stub(path: "/v2/sessions", body: Self.list("ses_laptop"))
        model.prepareToSwitch(to: laptop)
        await model.requestSession(id: "ses_laptop")
        XCTAssertNil(model.missingSessionID)
        await model.connectPairedDevice(laptop)
        await assertSoon { model.takeRequestedSession()?.id == "ses_laptop" }
    }

    func testDefaultFoldersBelongToTheirMac() async throws {
        let suite = "MacSwitchingTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        UserDefaultsNewSessionFolderStore(defaults: defaults).save("/Users/studio/work")

        XCTAssertEqual(
            UserDefaultsNewSessionFolderStore.forMac("studio", defaults: defaults).load(), "/Users/studio/work"
        )
        XCTAssertNil(UserDefaultsNewSessionFolderStore.forMac("laptop", defaults: defaults).load())
        XCTAssertEqual(
            UserDefaultsNewSessionFolderStore.forMac("studio", defaults: defaults).load(), "/Users/studio/work"
        )
    }

    func testOneMacsListNeverTakesDownAnothersAlerts() {
        let delivered = [
            DeliveredAlert(identifier: "mine", incidentID: "inc_1", macPublicKey: "studio"),
            DeliveredAlert(identifier: "theirs", incidentID: "inc_2", macPublicKey: "laptop"),
            DeliveredAlert(identifier: "inc_unknown", incidentID: nil),
        ]
        XCTAssertEqual(
            DeliveredAlert.stale(delivered, openIncidentIDs: [], macPublicKey: "studio", hasOtherMacs: true), ["mine"]
        )
        XCTAssertEqual(
            DeliveredAlert.stale(delivered, openIncidentIDs: [], macPublicKey: "studio"), ["mine", "inc_unknown"]
        )
    }

    private func assertSoon(_ condition: () -> Bool, line: UInt = #line) async {
        let held = await waitUntil(condition)
        XCTAssertTrue(held, line: line)
    }

    private func assertRefused(
        _ open: () async throws -> any AuthenticatedGatewayChannel, line: UInt = #line
    ) async {
        do {
            _ = try await open()
            XCTFail("a channel opened to the wrong Mac", line: line)
        } catch {
            XCTAssertEqual(error as? RemoteLinkCoordinator.ChannelError, .notRunning, line: line)
        }
    }
}

private extension RemoteLinkCoordinator {
    /// Fails unless the owner's record is that Mac's. `AlwaysReadyLinkConnector`
    /// has no channels, so its own refusal means the Mac was right.
    func openedMac(_ record: PairedDeviceRecord) async throws {
        do { _ = try await openGatewayChannel(toMac: record.mac.publicKey) }
        catch RemoteLinkTransportError.listenerUnavailable {}
    }
}
