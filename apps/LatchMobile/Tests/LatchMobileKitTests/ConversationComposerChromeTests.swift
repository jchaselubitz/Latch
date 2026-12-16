@testable import LatchMobileKit
import XCTest

final class ConversationComposerChromeTests: XCTestCase {
    func testQueuedMessageAvailabilityDoesNotEnableSlashCommandsDuringATurn() throws {
        func state(_ phase: String, pending: String? = nil) throws -> ConversationState {
            let json: [String: Any] = [
                "phase": phase, "sendMessage": ["enabled": true],
                "resolveRequest": ["enabled": false], "pendingRequest": pending as Any? ?? NSNull(),
            ]
            return try JSONDecoder().decode(ConversationState.self, from: JSONSerialization.data(withJSONObject: json))
        }
        let idle = try state("idle")
        for viewState in ConversationViewState.allCases {
            XCTAssertEqual(ConversationComposerChrome.canUseSlashCommands(
                viewState: viewState, state: idle, canSend: true
            ), viewState == .ready || viewState == .empty)
        }
        for phase in ["working", "awaiting_input", "starting", "exited", "unavailable", "future_phase"] {
            XCTAssertFalse(ConversationComposerChrome.canUseSlashCommands(
                viewState: .ready, state: try state(phase), canSend: true
            ), phase)
        }
        XCTAssertFalse(ConversationComposerChrome.canUseSlashCommands(viewState: .ready, state: nil, canSend: true))
        XCTAssertFalse(ConversationComposerChrome.canUseSlashCommands(viewState: .ready, state: idle, canSend: false))
        XCTAssertFalse(ConversationComposerChrome.canUseSlashCommands(
            viewState: .ready, state: try state("idle", pending: "permission"), canSend: true
        ))
    }
}
