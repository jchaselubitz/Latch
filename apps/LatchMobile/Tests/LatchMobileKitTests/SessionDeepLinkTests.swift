import XCTest

@testable import LatchMobileKit

/// `latch://sessions/<id>` is how Overlord opens a mission's live session.
/// The link names a session and nothing else, so parsing is strict: anything
/// that is not exactly one well-formed id is refused rather than looked up.
@MainActor
final class SessionDeepLinkTests: XCTestCase {
    override func setUp() {
        StubProtocol.reset()
        StubProtocol.stub(path: "/v2/capabilities", body: Self.capabilities)
        StubProtocol.stub(path: "/v2/sessions", body: Self.list(ids: ["ses_1"]))
    }

    func testParsesASessionLink() throws {
        let url = try XCTUnwrap(URL(string: "latch://sessions/ses_1a0d7323104aa9e0"))
        XCTAssertEqual(SessionDeepLink.sessionID(from: url), "ses_1a0d7323104aa9e0")
    }

    func testBuildsTheLinkItParses() throws {
        let url = try XCTUnwrap(SessionDeepLink.url(forSession: "ses_abc-123"))
        XCTAssertEqual(url.absoluteString, "latch://sessions/ses_abc-123")
        XCTAssertEqual(SessionDeepLink.sessionID(from: url), "ses_abc-123")
    }

    func testRefusesAnythingThatIsNotExactlyOneSessionID() {
        let refused = [
            "https://sessions/ses_1",
            "latch://session/ses_1",
            "latch://sessions",
            "latch://sessions/",
            "latch://sessions/ses_1/terminal",
            "latch://sessions/ses%201",
            "latch://sessions/\(String(repeating: "a", count: 129))",
        ]
        for string in refused {
            guard let url = URL(string: string) else { continue }
            XCTAssertNil(SessionDeepLink.sessionID(from: url), string)
        }
        XCTAssertNil(SessionDeepLink.url(forSession: ""))
        XCTAssertNil(SessionDeepLink.url(forSession: "../ses_1"))
    }

    func testALinkBeforeTheRouteIsUpWaitsForTheFirstListing() async throws {
        let model = makePairedModel()
        await model.requestSession(id: "ses_1")
        XCTAssertEqual(model.requestedSessionID, "ses_1")
        XCTAssertNil(model.takeRequestedSession())

        await model.connectPairedDevice(PairedDeviceRecord.test())

        XCTAssertEqual(model.takeRequestedSession()?.id, "ses_1")
        XCTAssertNil(model.requestedSessionID)
        XCTAssertNil(model.requestedSessionError)
    }

    func testALinkOnALiveRouteRereadsTheListForANewSession() async throws {
        let model = makePairedModel()
        await model.connectPairedDevice(PairedDeviceRecord.test())
        StubProtocol.stub(path: "/v2/sessions", body: Self.list(ids: ["ses_1", "ses_2"]))

        await model.requestSession(id: "ses_2")

        XCTAssertEqual(model.takeRequestedSession()?.id, "ses_2")
    }

    func testALinkToASessionTheMacDoesNotHaveExplainsItself() async throws {
        let model = makePairedModel()
        await model.connectPairedDevice(PairedDeviceRecord.test())

        await model.requestSession(id: "ses_gone")

        XCTAssertNil(model.requestedSessionID)
        XCTAssertNil(model.takeRequestedSession())
        let error = try XCTUnwrap(model.requestedSessionError)
        XCTAssertTrue(error.contains("ses_gone"))
        XCTAssertTrue(error.contains("Mac"))
    }

    private static let capabilities = gatewayCapabilitiesJSON(
        endpoints: creationEndpoints + #","stopSession":true"#
    )

    private static func list(ids: [String]) -> String {
        let rows = ids.map {
            """
            {"id":"\($0)","name":"shell","state":"running","cwd":"/Users/person/work",
             "command_label":"zsh","created_at":"2026-09-06T00:00:00Z"}
            """
        }
        return #"{"sessions":["# + rows.joined(separator: ",") + "]}"
    }
}
