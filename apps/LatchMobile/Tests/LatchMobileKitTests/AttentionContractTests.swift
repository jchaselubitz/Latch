import XCTest

@testable import LatchMobileKit

/// The generated attention types decode the shared examples, and a newer
/// host's unknown category does not fail the document.
final class AttentionContractTests: XCTestCase {
    private func fixture(_ name: String) throws -> Data {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        return try Data(contentsOf: root.appendingPathComponent("fixtures/attention/v1/\(name).json"))
    }

    private func decode<T: Decodable>(_ type: T.Type, _ name: String) throws -> T {
        try JSONDecoder().decode(type, from: fixture(name))
    }

    func testEveryExampleDecodes() throws {
        for name in ["incident-needs-input", "incident-resolved", "incident-synthetic"] {
            _ = try decode(AttentionIncident.self, name)
        }
        for name in ["event-opened", "event-updated", "event-acknowledged", "event-resolved"] {
            _ = try decode(AttentionEvent.self, name)
        }
        _ = try decode(AttentionList.self, "list")
        _ = try decode(AttentionHistory.self, "history")
        _ = try decode(AttentionDestination.self, "destination")
        _ = try decode(AttentionPreferences.self, "preferences")
    }

    func testTheGapFlagSelectsTheAnswer() throws {
        guard case .events(let page) = try decode(AttentionEventsResponse.self, "snapshot-events") else {
            return XCTFail("expected events")
        }
        XCTAssertEqual(page.events.map(\.type), [.updated, .acknowledged])
        guard case .gap(let gap) = try decode(AttentionEventsResponse.self, "snapshot-gap") else {
            return XCTFail("expected a gap")
        }
        XCTAssertEqual(gap.gapReason, .cursorExpired)
        XCTAssertEqual(gap.snapshot.incidents.count, 1)
    }

    func testAnUnknownCategoryIsGeneric() throws {
        let text = String(decoding: try fixture("event-opened"), as: UTF8.self)
            .replacingOccurrences(of: #""needs_input""#, with: #""disk_full""#)
        let event = try JSONDecoder().decode(AttentionEvent.self, from: Data(text.utf8))
        XCTAssertEqual(event.category, .unknown)
    }
}
