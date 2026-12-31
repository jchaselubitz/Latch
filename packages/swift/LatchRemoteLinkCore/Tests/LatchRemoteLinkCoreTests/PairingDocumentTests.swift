import Foundation
import LatchRemoteLinkCore
import XCTest

final class PairingDocumentTests: XCTestCase {
    func testTheFixtureDecodesAndReencodesAsCompactSortedJSON() throws {
        let document = try Fixture.decode(PairingDocument.self, from: "pairing-document.json")
        XCTAssertEqual(document.version, PairingDocument.currentVersion)
        XCTAssertEqual(document.enrollmentId, "enr_00000000000000000000000000000001")
        XCTAssertEqual(document.expiresAt, 1_788_768_300)
        XCTAssertEqual(document.macName, "Studio Mac")

        let encoded = try document.encodedString()
        XCTAssertTrue(encoded.hasPrefix(#"{"admissionCode":"#))
        XCTAssertTrue(encoded.hasSuffix(#""macName":"Studio Mac","version":1}"#))
        XCTAssertEqual(try JSONDecoder().decode(PairingDocument.self, from: Data(encoded.utf8)), document)
    }
}

final class ControlPlaneAddressTests: XCTestCase {
    func testPlainHTTPIsOnlyForThisMachine() {
        let permitted = [
            "https://control.example", "HTTPS://control.example", "http://127.0.0.1:8080",
            "http://127.1.2.3", "http://localhost:3000", "http://LocalHost", "http://[::1]:8080"
        ]
        let refused = [
            "http://control.example", "http://128.0.0.1", "http://127.0.0", "http://127.0.0.256",
            "ftp://control.example", "https://", "control.example"
        ]
        for address in permitted {
            XCTAssertTrue(ControlPlaneAddress.isPermitted(URL(string: address)!), address)
        }
        for address in refused {
            guard let url = URL(string: address) else { continue }
            XCTAssertFalse(ControlPlaneAddress.isPermitted(url), address)
        }
    }
}

final class ContractDateTests: XCTestCase {
    func testReadsWholeFractionalAndLongFractionTimestamps() {
        XCTAssertEqual(ContractDate.parse("2026-12-14T12:00:02Z"), Date(timeIntervalSince1970: 1_797_249_602))
        let fractional = ContractDate.parse("2026-12-14T12:00:02.500Z")?.timeIntervalSince1970 ?? 0
        XCTAssertEqual(fractional, 1_797_249_602.5, accuracy: 0.001)
        XCTAssertNotNil(ContractDate.parse("2026-12-14T12:00:02.123456789Z"))
        XCTAssertNil(ContractDate.parse("yesterday"))
    }
}
