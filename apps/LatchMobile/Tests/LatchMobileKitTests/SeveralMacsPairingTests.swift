import XCTest

@testable import LatchMobileKit
@testable import LatchNotificationKit

/// Pairing one phone with several Macs: what is kept, replaced and removed.
@MainActor
final class SeveralMacsPairingTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_700_000_000)
    private let studio = String(repeating: "2", count: 64)
    private let laptop = String(repeating: "3", count: 64)

    private let identities = MemoryDeviceIdentityRing()
    private let devices = FlakyCollectionStore()
    private let control = FakeControlPlane()
    private let keys = MemoryNotificationKeys()

    private func makeModel() -> PairingModel {
        PairingModel(
            identities: identities,
            devices: devices,
            notificationKeys: keys.ring,
            camera: StubCameraAuthorization(.authorized),
            deviceName: "iPhone",
            enrollmentProvider: ApprovingEnrollmentProvider(identities: identities),
            clientFactory: { [control] _ in control }
        )
    }

    private func code(mac: String, name: String) -> String {
        let id = "enr_\(String(repeating: "1", count: 32))"
        let object: [String: Any] = [
            "version": 1, "controlPlane": "https://control.example", "enrollmentId": id,
            "hostPublicKey": mac, "admissionCode": "\(id).\(String(repeating: "4", count: 64))",
            "enrollmentSecret": String(repeating: "5", count: 64),
            "expiresAt": UInt64(now.addingTimeInterval(240).timeIntervalSince1970), "macName": name,
        ]
        return String(decoding: try! JSONSerialization.data(withJSONObject: object), as: UTF8.self)
    }

    private func pair(_ model: PairingModel, mac: String, name: String) async {
        await model.beginScanning()
        model.scanned(code(mac: mac, name: name), now: now)
        await model.confirm(now: now)
        await model.confirmComparison()
    }

    func testASecondMacIsAddedWithItsOwnIdentityAndUsed() async throws {
        let model = makeModel()
        await model.restore()
        await pair(model, mac: studio, name: "Studio")
        await pair(model, mac: laptop, name: "Laptop")

        XCTAssertEqual(model.records.map(\.mac.displayName), ["Studio", "Laptop"])
        XCTAssertEqual(model.record?.mac.publicKey, laptop)
        XCTAssertEqual(Set(model.records.map(\.devicePublicKey)).count, 2)
        for record in model.records {
            let key = try identities.privateKey(for: record.devicePublicKey)
            XCTAssertEqual(LatchNotificationKit.HexCoding.encode(key.publicKey.rawRepresentation), record.devicePublicKey)
        }

        XCTAssertNotNil(model.select(studio))
        let relaunched = makeModel()
        await relaunched.restore()
        XCTAssertEqual(relaunched.records, model.records)
        XCTAssertEqual(relaunched.record?.mac.publicKey, studio, "the choice of Mac survives a relaunch")
        XCTAssertNil(relaunched.select("not a paired Mac"))
    }

    func testLeavingOrFailingTheFlowKeepsThePairedMac() async {
        let model = makeModel()
        await model.restore()
        await pair(model, mac: studio, name: "Studio")
        let paired = model.state

        await model.beginScanning()
        XCTAssertEqual(model.state, .scanning)
        await model.refreshPermission()
        await model.restore()
        XCTAssertEqual(model.state, .scanning, "a refresh must not end a pairing in progress")
        model.scanned("not a code", now: now)
        guard case .failed = model.state else { return XCTFail("a bad code was accepted") }
        model.cancel()
        XCTAssertEqual(model.state, paired)
    }

    func testUnpairingOneMacLeavesTheOther() async throws {
        let model = makeModel()
        await model.restore()
        await pair(model, mac: studio, name: "Studio")
        await pair(model, mac: laptop, name: "Laptop")
        _ = keys.ring.notificationKey(forMac: studio)
        _ = keys.ring.notificationKey(forMac: laptop)
        let gone = try XCTUnwrap(model.records.first)
        let kept = try XCTUnwrap(model.records.last)

        await model.revoke(studio)

        XCTAssertEqual(model.records, [kept])
        XCTAssertEqual(model.state, .paired(kept))
        XCTAssertEqual(control.revoked, [gone.deviceId])
        XCTAssertThrowsError(try identities.privateKey(for: gone.devicePublicKey))
        XCTAssertNoThrow(try identities.privateKey(for: kept.devicePublicKey))
        XCTAssertEqual(keys.ring.candidates().map(\.macPublicKey), [laptop])

        await model.revoke()
        XCTAssertEqual(model.records, [])
        XCTAssertEqual(model.state, .idle)
    }

    func testPairingTheSameMacAgainReplacesItWithAFreshIdentity() async throws {
        let model = makeModel()
        await model.restore()
        await pair(model, mac: studio, name: "Studio")
        await pair(model, mac: laptop, name: "Laptop")
        let first = try XCTUnwrap(model.records.first)

        await pair(model, mac: studio, name: "Studio renamed")

        XCTAssertEqual(model.records.map(\.mac.displayName), ["Studio renamed", "Laptop"])
        let second = try XCTUnwrap(model.record)
        // The Mac refuses to enroll a key it already holds.
        XCTAssertNotEqual(second.devicePublicKey, first.devicePublicKey)
        XCTAssertNoThrow(try identities.privateKey(for: second.devicePublicKey))
        XCTAssertThrowsError(try identities.privateKey(for: first.devicePublicKey))
        XCTAssertEqual(control.revoked, [first.deviceId], "the replaced enrollment must stop alerting")
    }

    func testARevokeIsRecordedOnThatMacOnly() async throws {
        let model = makeModel()
        await model.restore()
        await pair(model, mac: studio, name: "Studio")
        await pair(model, mac: laptop, name: "Laptop")
        control.rejected = [try XCTUnwrap(model.records.first).deviceId]

        await model.refreshAllPermissions()

        XCTAssertEqual(model.records.map(\.revoked), [true, false])
        XCTAssertNil(model.records.first?.accessToken)
        XCTAssertEqual(model.state, .paired(try XCTUnwrap(model.records.last)))
    }

    func testEveryPairedMacCanAlertThisPhone() async throws {
        let model = makeModel()
        await model.restore()
        await pair(model, mac: studio, name: "Studio")
        await model.pushTokenReceived(Data([0xAB]))
        XCTAssertTrue(model.pushRegistered)

        await pair(model, mac: laptop, name: "Laptop")
        XCTAssertFalse(model.pushRegistered)
        await model.registerPushIfPossible()

        XCTAssertTrue(model.pushRegistered)
        XCTAssertEqual(control.registered, model.records.map { "token-\($0.deviceId)" })
    }

    func testAnUpgradedPhoneKeepsItsMacIdentityAndNotificationKey() async throws {
        let earlier = try identities.loadOrCreate()
        let shared = try XCTUnwrap(NotificationKeyStore(storage: keys.sharedStorage).loadOrCreate())
        let record = PairedDeviceRecord(
            deviceId: "dev_old", name: "iPhone", devicePublicKey: earlier.publicKey,
            mac: PairedMac(deviceId: "host", publicKey: studio, name: "Studio"), permission: .control,
            comparison: "c", controlPlane: URL(string: "https://control.example")!, accessToken: "t"
        )
        // What the collection store reads from a one-pairing build's item.
        try devices.save(PairedDeviceCollection(records: [record]))

        let model = makeModel()
        await model.restore()

        XCTAssertEqual(model.state, .paired(record))
        XCTAssertNoThrow(try identities.privateKey(for: earlier.publicKey))
        XCTAssertNotEqual(model.identity?.publicKey, earlier.publicKey, "the next Mac gets a new key")
        let candidates = keys.ring.candidates()
        XCTAssertEqual(candidates.map(\.macPublicKey), [studio])
        XCTAssertEqual(candidates.first?.key.rawRepresentation, shared.rawRepresentation)
    }

    func testPairingsThatCannotBeReadAreNotOverwritten() async throws {
        let setup = makeModel()
        await setup.restore()
        await pair(setup, mac: studio, name: "Studio")

        devices.failsToLoad = true
        let model = makeModel()
        await model.restore()
        await pair(model, mac: laptop, name: "Laptop")
        guard case .failed = model.state else { return XCTFail("paired over an unreadable store") }

        devices.failsToLoad = false
        await pair(model, mac: laptop, name: "Laptop")
        XCTAssertEqual(model.records.map(\.mac.publicKey), [studio, laptop])
    }

    func testAModelForOneMacStillRefusesASecond() async {
        let store = MemoryDeviceIdentityStore()
        let model = PairingModel(
            identityStore: store, deviceStore: MemoryPairedDeviceStore(record: .test()),
            camera: StubCameraAuthorization(.authorized)
        )
        await model.restore()
        XCTAssertFalse(model.canAddPairing)
        await model.beginScanning()
        XCTAssertNotEqual(model.state, .scanning)
        model.forget()
        XCTAssertTrue(model.canAddPairing)
        XCTAssertEqual(model.state, .idle)
    }
}

// MARK: - Fakes

private final class FlakyCollectionStore: PairedDeviceCollectionStoring, @unchecked Sendable {
    private let store = MemoryPairedDeviceCollectionStore()
    var failsToLoad = false

    func load() throws -> PairedDeviceCollection {
        if failsToLoad { throw DeviceIdentityError.keychain(status: -25308, operation: "read") }
        return try store.load()
    }

    func save(_ collection: PairedDeviceCollection) throws { try store.save(collection) }
}

/// Approves whatever is scanned, enrolling the identity offered for it.
private struct ApprovingEnrollmentProvider: RemoteEnrollmentProviding {
    struct Session: RemoteEnrollmentSession {
        let comparison = "0123 4567 89ab cdef"
        let record: PairedDeviceRecord
        func awaitApprovedRecord() async throws -> PairedDeviceRecord { record }
        func close() async {}
    }

    let identities: MemoryDeviceIdentityRing

    func prepare(
        payload: PairingPayload, deviceName: String, permission: DevicePermission
    ) async throws -> any RemoteEnrollmentSession {
        let key = LatchNotificationKit.HexCoding.encode(try identities.privateKey().publicKey.rawRepresentation)
        let deviceID = "dev_\(key.prefix(8))"
        return Session(record: PairedDeviceRecord(
            deviceId: deviceID, name: deviceName, devicePublicKey: key,
            mac: PairedMac(deviceId: "host-\(payload.macName)", publicKey: payload.hostPublicKey, name: payload.macName),
            permission: permission, comparison: comparison, controlPlane: payload.controlPlane,
            accessToken: "token-\(deviceID)"
        ))
    }

    private var comparison: String { "0123 4567 89ab cdef" }
}

private final class FakeControlPlane: ControlPlaneClient, @unchecked Sendable {
    var rejected: Set<String> = []
    private(set) var revoked: [String] = []
    private(set) var registered: [String] = []

    func device(deviceId: String, accessToken: String) async throws -> PairingConfirmation {
        if rejected.contains(deviceId) { throw ControlPlaneError.rejected("revoked") }
        return PairingConfirmation(
            device: .init(deviceId: deviceId, name: "iPhone", permission: .control, revoked: false),
            mac: .init(publicKey: "")
        )
    }

    func revoke(deviceId: String, accessToken: String) async throws { revoked.append(deviceId) }
    func registerPush(token: String, accessToken: String) async throws { registered.append(accessToken) }
    func unregisterPush(accessToken: String) async throws {}
}

private final class MemoryNotificationKeys: @unchecked Sendable {
    private let lock = NSLock()
    private var scoped: [String: Data] = [:]
    private var shared: Data?

    var sharedStorage: NotificationKeyStore.Storage {
        .init(
            read: { self.lock.withLock { self.shared } },
            write: { data in self.lock.withLock { self.shared = data }; return true }
        )
    }

    var ring: NotificationKeyRing {
        NotificationKeyRing(
            storage: .init(
                macs: { self.lock.withLock { self.scoped.keys.sorted() } },
                key: { mac in
                    .init(
                        read: { self.lock.withLock { self.scoped[mac] } },
                        write: { data in self.lock.withLock { self.scoped[mac] = data }; return true }
                    )
                },
                remove: { mac in self.lock.withLock { self.scoped[mac] = nil } }
            ),
            shared: sharedStorage,
            removeShared: { self.lock.withLock { self.shared = nil } }
        )
    }
}
