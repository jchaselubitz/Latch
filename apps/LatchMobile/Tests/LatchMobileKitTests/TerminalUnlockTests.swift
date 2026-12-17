import XCTest

@testable import LatchMobileKit

@MainActor
final class TerminalUnlockTests: XCTestCase {
    private enum Broken: Error { case now }

    func testAPassedCheckOpensTheTerminalAndHoldsForTheGraceWindow() async {
        let clock = MutableClock()
        let authenticator = StubDeviceOwnerAuthenticator()
        let unlock = TerminalUnlock(
            authenticator: authenticator,
            grace: 60,
            now: { clock.now }
        )

        XCTAssertFalse(unlock.isUnlocked)
        let opened = await unlock.unlock(reason: "test")
        XCTAssertTrue(opened)
        XCTAssertTrue(unlock.isUnlocked)
        XCTAssertEqual(authenticator.prompts, 1)

        // Inside the window: no second prompt, which is the whole reason a
        // person can attach, read something else, and reattach.
        clock.advance(30)
        let answer1 = await unlock.unlock(reason: "test")
        XCTAssertTrue(answer1)
        XCTAssertEqual(authenticator.prompts, 1)

        // Past it: asked again.
        clock.advance(31)
        XCTAssertFalse(unlock.isUnlocked)
        let answer2 = await unlock.unlock(reason: "test")
        XCTAssertTrue(answer2)
        XCTAssertEqual(authenticator.prompts, 2)
    }

    /// A cancelled prompt is an answer, not a malfunction: the terminal stays
    /// shut and nothing is reported, because the person just declined it.
    func testACancelledCheckLeavesTheTerminalShutAndSaysNothing() async {
        let authenticator = StubDeviceOwnerAuthenticator(approves: false)
        let unlock = TerminalUnlock(authenticator: authenticator, grace: 60)

        let answer1 = await unlock.unlock(reason: "test")
        XCTAssertFalse(answer1)
        XCTAssertFalse(unlock.isUnlocked)
        XCTAssertNil(unlock.failure)
    }

    /// A device with no passcode has no owner check to run, so the terminal is
    /// refused rather than opened without one.
    func testADeviceWithNoPasscodeIsRefusedRatherThanWavedThrough() async {
        let unlock = TerminalUnlock(
            authenticator: StubDeviceOwnerAuthenticator(available: false),
            grace: 60
        )

        let answer1 = await unlock.unlock(reason: "test")
        XCTAssertFalse(answer1)
        XCTAssertFalse(unlock.isUnlocked)
        XCTAssertNotNil(unlock.failure)
    }

    func testACheckThatCouldNotRunIsReportedAndDoesNotOpenTheTerminal() async {
        let unlock = TerminalUnlock(
            authenticator: StubDeviceOwnerAuthenticator(failure: Broken.now),
            grace: 60
        )

        let answer1 = await unlock.unlock(reason: "test")
        XCTAssertFalse(answer1)
        XCTAssertFalse(unlock.isUnlocked)
        XCTAssertNotNil(unlock.failure)
    }

    func testLockingEndsTheGraceWindow() async {
        let authenticator = StubDeviceOwnerAuthenticator()
        let unlock = TerminalUnlock(authenticator: authenticator, grace: 600)

        let answer1 = await unlock.unlock(reason: "test")
        XCTAssertTrue(answer1)
        unlock.lock()
        XCTAssertFalse(unlock.isUnlocked)
        let answer2 = await unlock.unlock(reason: "test")
        XCTAssertTrue(answer2)
        XCTAssertEqual(authenticator.prompts, 2)
    }
}
