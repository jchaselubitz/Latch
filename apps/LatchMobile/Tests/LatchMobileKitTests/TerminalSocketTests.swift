import XCTest

@testable import LatchMobileKit

final class TerminalSocketTests: XCTestCase {
    private actor Recorder {
        var events: [TerminalSocketEvent] = []
        var opens = 0
        func record(_ event: TerminalSocketEvent) { events.append(event) }
        func opened() { opens += 1 }

        var closeReasons: [TerminalCloseReason?] {
            events.compactMap { event in
                if case .closed(let reason, _) = event { return .some(reason) }
                return nil
            }
        }

        var output: [Data] {
            events.compactMap { event in
                if case .output(let data) = event { return data }
                return nil
            }
        }
    }

    private func drain() async {
        try? await Task.sleep(for: .milliseconds(120))
    }

    func testOutputFramesReachTheHandler() async {
        let connection = ScriptedTerminalConnection(output: [Data([0x1b, 0x5b, 0x41]), Data("hi".utf8)])
        let recorder = Recorder()
        let socket = TerminalSocket(
            makeConnection: { connection },
            eventHandler: { await recorder.record($0) }
        )
        await socket.start()
        await drain()
        await socket.stop()

        let output = await recorder.output
        XCTAssertEqual(output, [Data([0x1b, 0x5b, 0x41]), Data("hi".utf8)])
    }

    func testInputIsSentAsBinary() async throws {
        let connection = ScriptedTerminalConnection(output: [Data("x".utf8)])
        let socket = TerminalSocket(makeConnection: { connection }, eventHandler: { _ in })
        await socket.start()
        await drain()
        try await socket.send(Data([0x03]))
        await socket.stop()

        XCTAssertEqual(connection.binary, [Data([0x03])])
        XCTAssertTrue(connection.control.isEmpty)
    }

    func testResizeIsAControlFrameWithTheDeclaredShape() async throws {
        let connection = ScriptedTerminalConnection(output: [Data("x".utf8)])
        let socket = TerminalSocket(makeConnection: { connection }, eventHandler: { _ in })
        await socket.start()
        await drain()
        try await socket.resize(cols: 100, rows: 30)
        await socket.stop()

        XCTAssertTrue(connection.binary.isEmpty, "a resize must never be typed into the pane")
        let frame = try XCTUnwrap(connection.control.first)
        let decoded = try JSONDecoder().decode(
            TerminalResizeFrame.self,
            from: Data(frame.utf8)
        )
        XCTAssertEqual(decoded, TerminalResizeFrame(cols: 100, rows: 30))
        XCTAssertEqual(decoded.type, "resize")
    }

    func testStolenCloseCodeSurfacesAsStolen() async {
        let recorder = Recorder()
        let socket = TerminalSocket(
            makeConnection: { ScriptedTerminalConnection(output: [Data("x".utf8)], closeCode: 4409) },
            eventHandler: { await recorder.record($0) }
        )
        await socket.start()
        await drain()

        let reasons = await recorder.closeReasons
        XCTAssertEqual(reasons, [.stolen])
    }

    func testSessionExitedCloseCodeSurfacesAsSessionExited() async {
        let recorder = Recorder()
        let socket = TerminalSocket(
            makeConnection: { ScriptedTerminalConnection(output: [Data("x".utf8)], closeCode: 4410) },
            eventHandler: { await recorder.record($0) }
        )
        await socket.start()
        await drain()

        let reasons = await recorder.closeReasons
        XCTAssertEqual(reasons, [.sessionExited])
    }

    func testATransportFailureWithNoCloseCodeReportsDetailInsteadOfAReason() async {
        let recorder = Recorder()
        let socket = TerminalSocket(
            makeConnection: { ScriptedTerminalConnection(output: [], failsWithoutClosing: true) },
            eventHandler: { await recorder.record($0) }
        )
        await socket.start()
        await drain()

        let events = await recorder.events
        let closed = events.compactMap { event -> (TerminalCloseReason?, String?)? in
            if case .closed(let reason, let detail) = event { return (reason, detail) }
            return nil
        }
        XCTAssertEqual(closed.count, 1)
        XCTAssertNil(closed.first?.0)
        XCTAssertNotNil(closed.first?.1)
    }

    /// The one deliberate divergence from `ConversationSocket`. Reopening a
    /// terminal is another steal, so a closed socket stays closed.
    func testAClosedSocketDoesNotReconnectOnItsOwn() async {
        let recorder = Recorder()
        let socket = TerminalSocket(
            makeConnection: {
                await recorder.opened()
                return ScriptedTerminalConnection(output: [Data("x".utf8)], closeCode: 4409)
            },
            eventHandler: { await recorder.record($0) }
        )
        await socket.start()
        // Long enough for `ConversationSocket`'s first two backoff delays.
        try? await Task.sleep(for: .milliseconds(900))

        let opens = await recorder.opens
        XCTAssertEqual(opens, 1)
        let reasons = await recorder.closeReasons
        XCTAssertEqual(reasons, [.stolen], "one close, not a retry loop")
    }
}
