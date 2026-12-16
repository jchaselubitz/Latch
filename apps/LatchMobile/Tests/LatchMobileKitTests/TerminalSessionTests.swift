import XCTest

@testable import LatchMobileKit

@MainActor
final class TerminalSessionTests: XCTestCase {
    private actor Sizes {
        var declared: [(cols: Int, rows: Int)] = []
        func record(cols: Int, rows: Int) { declared.append((cols, rows)) }
        var count: Int { declared.count }
        var first: (cols: Int, rows: Int)? { declared.first }
    }

    /// A connection that never yields, so the session stays `.attached` for
    /// the duration of a test.
    private func openConnection() -> ScriptedTerminalConnection {
        ScriptedTerminalConnection(output: [Data("ready".utf8)])
    }

    private func settle() async {
        try? await Task.sleep(for: .milliseconds(120))
    }

    func testAttachDeclaresTheRequestedSize() async {
        let sizes = Sizes()
        let connection = openConnection()
        let session = TerminalSession(sessionID: "ses_a") { cols, rows in
            await sizes.record(cols: cols, rows: rows)
            return connection
        }

        session.attach(cols: 100, rows: 30)
        await settle()

        let declared = await sizes.first
        XCTAssertEqual(declared?.cols, 100)
        XCTAssertEqual(declared?.rows, 30)
        XCTAssertEqual(session.cols, 100)
        XCTAssertEqual(session.rows, 30)
    }

    func testAttachReportsAttachedAndHoldingTheSurface() async {
        let connection = openConnection()
        let session = TerminalSession(sessionID: "ses_a") { _, _ in connection }

        session.attach(cols: 80, rows: 24)
        await settle()

        XCTAssertEqual(session.state, .attached)
        XCTAssertTrue(session.stoleSurface)
    }

    func testOutputArrivesOnTheStream() async {
        let connection = ScriptedTerminalConnection(output: [Data("frame".utf8)])
        let session = TerminalSession(sessionID: "ses_a") { _, _ in connection }
        let stream = session.output

        session.attach(cols: 80, rows: 24)
        var iterator = stream.makeAsyncIterator()
        let first = await iterator.next()

        XCTAssertEqual(first, Data("frame".utf8))
    }

    func testInputIsSentAsBinaryAndResizeAsControl() async {
        let connection = openConnection()
        let session = TerminalSession(sessionID: "ses_a") { _, _ in connection }

        session.attach(cols: 80, rows: 24)
        await settle()
        session.send([0x03])
        session.resize(cols: 100, rows: 30)
        await settle()

        XCTAssertEqual(connection.binary, [Data([0x03])])
        XCTAssertEqual(connection.control.count, 1)
    }

    func testResizeToTheSameGridSendsNothing() async {
        let connection = openConnection()
        let session = TerminalSession(sessionID: "ses_a") { _, _ in connection }

        session.attach(cols: 80, rows: 24)
        await settle()
        session.resize(cols: 80, rows: 24)
        await settle()

        XCTAssertTrue(connection.control.isEmpty)
    }

    func testStolenCloseLeavesTheSessionClosedAndNotHoldingTheSurface() async {
        let session = TerminalSession(sessionID: "ses_a") { _, _ in
            ScriptedTerminalConnection(output: [Data("x".utf8)], closeCode: 4409)
        }

        session.attach(cols: 80, rows: 24)
        await settle()

        XCTAssertEqual(session.state, .closed(.stolen))
        XCTAssertFalse(session.stoleSurface)
    }

    func testSessionExitedCloseIsReportedAsItsOwnReason() async {
        let session = TerminalSession(sessionID: "ses_a") { _, _ in
            ScriptedTerminalConnection(output: [Data("x".utf8)], closeCode: 4410)
        }

        session.attach(cols: 80, rows: 24)
        await settle()

        XCTAssertEqual(session.state, .closed(.sessionExited))
    }

    func testDetachReleasesTheSurfaceAndCancelsTheConnection() async {
        let connection = openConnection()
        let session = TerminalSession(sessionID: "ses_a") { _, _ in connection }

        session.attach(cols: 80, rows: 24)
        await settle()
        session.detach()
        await settle()

        XCTAssertEqual(session.state, .closed(.detached))
        XCTAssertFalse(session.stoleSurface)
        XCTAssertTrue(connection.wasCancelled)
    }

    /// A closed terminal must not take the surface back on its own; only a
    /// deliberate `attach` reopens one.
    func testAClosedSessionDoesNotReattachOnItsOwn() async {
        let opens = Sizes()
        let session = TerminalSession(sessionID: "ses_a") { cols, rows in
            await opens.record(cols: cols, rows: rows)
            return ScriptedTerminalConnection(output: [Data("x".utf8)], closeCode: 4409)
        }

        session.attach(cols: 80, rows: 24)
        try? await Task.sleep(for: .milliseconds(900))

        let count = await opens.count
        XCTAssertEqual(count, 1)
        XCTAssertEqual(session.state, .closed(.stolen))
    }

    func testAttachWhileAttachedDoesNotOpenASecondConnection() async {
        let opens = Sizes()
        let connection = openConnection()
        let session = TerminalSession(sessionID: "ses_a") { cols, rows in
            await opens.record(cols: cols, rows: rows)
            return connection
        }

        session.attach(cols: 80, rows: 24)
        await settle()
        session.attach(cols: 80, rows: 24)
        await settle()

        let count = await opens.count
        XCTAssertEqual(count, 1)
    }
}
