import LatchRemoteLinkCore
import XCTest

/// Decodes the repository's shared Remote Link fixtures.
enum Fixture {
    private static let directory = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent() // LatchRemoteLinkCoreTests
        .deletingLastPathComponent() // Tests
        .deletingLastPathComponent() // LatchRemoteLinkCore
        .deletingLastPathComponent() // swift
        .deletingLastPathComponent() // packages
        .deletingLastPathComponent()
        .appendingPathComponent("fixtures/remote-link/v1")

    static func decode<T: Decodable>(_ type: T.Type, from name: String) throws -> T {
        try JSONDecoder().decode(T.self, from: Data(contentsOf: directory.appendingPathComponent(name)))
    }
}

final class RemoteLinkModelTests: XCTestCase {
    func testAnUnknownPermissionDoesNotFailTheDirectory() throws {
        struct Response: Decodable { let links: [RemoteLinkDirectoryEntry] }
        let links = try Fixture.decode(Response.self, from: "remote-links.json").links
        XCTAssertEqual(links.map(\.peerDeviceId), ["dev_fixture_00000001", "dev_fixture_00000002"])
        XCTAssertEqual(links[0].devicePermission, .control)
        XCTAssertEqual(links[0].grantRevision, 7)
        XCTAssertEqual(links[1].permission, "future-permission")
        XCTAssertNil(links[1].devicePermission)
    }

    func testRelayAdmission() throws {
        let admission = try Fixture.decode(RelayAdmission.self, from: "relay-admission.json")
        XCTAssertEqual(admission.version, 1)
        XCTAssertEqual(admission.relayUrl.absoluteString, "wss://relay.example/v1/connect")
        XCTAssertEqual(admission.expiresAt, 1_788_768_060)
    }

    func testLeaseExtensionReadsItsClaimFromTheExtensionKey() throws {
        let lease = try Fixture.decode(RelayLeaseExtension.self, from: "relay-lease-extension.json")
        XCTAssertEqual(lease.leaseId, "lease_00000000000000000000000000000001")
        XCTAssertEqual(lease.expiresAt, 1_788_768_600)
        XCTAssertTrue(lease.claim.hasSuffix(".e30.c2ln"))
    }

    func testPermissionsFormALadder() throws {
        struct Enrollment: Decodable {
            struct Message: Decodable { let permission: DevicePermission }
            let proposal: Message
            let receipt: Message
        }
        let enrollment = try Fixture.decode(Enrollment.self, from: "enrollment.json")
        XCTAssertEqual(enrollment.proposal.permission, .control)
        XCTAssertEqual(enrollment.receipt.permission, .control)

        let ladder: [DevicePermission] = [.observe, .interact, .control]
        XCTAssertEqual(DevicePermission.allCases, ladder)
        for (held, grant) in ladder.enumerated() {
            for (needed, required) in ladder.enumerated() {
                XCTAssertEqual(grant.permits(required), held >= needed, "\(grant) permits \(required)")
            }
        }
    }
}
