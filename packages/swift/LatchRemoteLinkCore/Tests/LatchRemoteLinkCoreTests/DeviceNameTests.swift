import LatchRemoteLinkCore
import XCTest

final class DeviceNameTests: XCTestCase {
    private struct Names: Decodable {
        struct Policy: Decodable { let maxBytes: Int }
        struct Rejected: Decodable { let name: String }
        let policy: Policy
        let accepted: [String]
        let rejected: [Rejected]
    }

    private func phone(_ raw: String) -> String { DeviceName.enrollable(raw, policy: .phone, fallback: "iPhone") }
    private func mac(_ raw: String) -> String { DeviceName.enrollable(raw, policy: .mac, fallback: "Latch Mac") }

    func testTheSharedFixture() throws {
        let names = try Fixture.decode(Names.self, from: "device-names.json")
        XCTAssertEqual(names.policy.maxBytes, DeviceName.maxEnrollableNameBytes)
        for name in names.accepted {
            XCTAssertEqual(phone(name), name)
            XCTAssertEqual(mac(name), name)
        }
        for rejected in names.rejected { XCTAssertNotEqual(phone(rejected.name), rejected.name) }
    }

    func testTypographicPunctuationIsFolded() {
        XCTAssertEqual(phone("Jake\u{2019}s iPhone \u{2014} work"), "Jake's iPhone - work")
        XCTAssertEqual(mac("Jake\u{2019}s Mac \u{2014} work"), "Jake's Mac - work")
        XCTAssertEqual(mac("Zoe\u{308}"), "Zo\u{eb}")
    }

    func testAnEmptyResultUsesTheFallback() {
        XCTAssertEqual(phone(" \n\u{1F4F1} "), "iPhone")
        XCTAssertEqual(mac(" \n\u{1F4BB} "), "Latch Mac")
    }

    /// The two apps bound and filter a name differently on purpose.
    func testEachPolicyKeepsItsOwnBounds() {
        let wide = String(repeating: "\u{5c0f}", count: 70)
        XCTAssertEqual(phone(wide).count, 26) // 80 bytes at 3 bytes each
        XCTAssertEqual(mac(wide).count, 64)
        XCTAssertEqual(phone(String(repeating: "a", count: 90)).count, 64)

        // q with a combining dot has no precomposed form.
        XCTAssertEqual(phone("q\u{307}x"), "q\u{307}x")
        XCTAssertEqual(mac("q\u{307}x"), "q x")
    }
}
