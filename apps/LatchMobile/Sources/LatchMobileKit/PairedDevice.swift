import Foundation
import LatchRemoteLinkCore

/// What a paired phone is allowed to do, as the Mac stores it.
///
/// Defined in LatchRemoteLinkCore, which the desktop app shares. The phone
/// never decides its own permission — it displays the one the Mac granted, so
/// that a screen missing a control has a stated reason rather than looking
/// broken.
public typealias DevicePermission = LatchRemoteLinkCore.DevicePermission

extension DevicePermission {
    public var label: String {
        switch self {
        case .observe: return "Watch only"
        case .interact: return "Watch and reply"
        case .control: return "Full terminal control"
        }
    }

    public var explanation: String {
        switch self {
        case .observe:
            return "This phone can read sessions and transcripts. Sending is off."
        case .interact:
            return "This phone can read sessions and send messages and prompt answers."
        case .control:
            return "This phone can also type into the terminal and resize it."
        }
    }

    /// An unrecognized grant degrades to the least privilege rather than to
    /// the default: a grant this build cannot model is not a grant it may
    /// assume is generous.
    public static func granted(_ raw: String?) -> DevicePermission {
        raw.flatMap(DevicePermission.init(rawValue:)) ?? .observe
    }
}

/// The Mac this phone is paired with, as pinned at pairing time.
public struct PairedMac: Codable, Equatable, Sendable {
    /// Opaque identifier the control plane uses for the Mac.
    public let deviceId: String
    /// The pinned identity. Every later connection verifies the peer static
    /// key against this value; a mismatch is an impersonation, not a retry.
    public let publicKey: String
    /// Display name. Advisory only — the key is the identity.
    public let name: String?

    public init(deviceId: String, publicKey: String, name: String? = nil) {
        self.deviceId = deviceId
        self.publicKey = publicKey
        self.name = name
    }

    /// What to show as the Mac's title.
    public var displayName: String {
        if let name, !name.isEmpty { return name }
        return "Mac \(HexCoding.abbreviate(publicKey))"
    }

    public var shortFingerprint: String {
        HexCoding.abbreviate(publicKey)
    }
}

/// The record this phone keeps after a successful pairing.
///
/// It holds a bearer token for the control plane, so it belongs in the
/// keychain rather than `UserDefaults` — the same rule the gateway link
/// follows. The pairing secret is deliberately absent: it is one-time, it was
/// consumed by enrollment, and keeping it would recreate the thing pairing
/// exists to make short-lived.
public struct PairedDeviceRecord: Codable, Equatable, Sendable {
    /// Opaque identifier the Mac and control plane know this phone by.
    public let deviceId: String
    /// The label shown on the Mac's device list.
    public let name: String
    /// This phone's public identity, as enrolled.
    public let devicePublicKey: String
    /// The Mac this phone is paired with.
    public let mac: PairedMac
    /// The permission the Mac granted.
    public var permission: DevicePermission
    /// Whether the Mac has revoked this phone. A revoked record is kept rather
    /// than deleted so the app can say why it stopped working.
    public var revoked: Bool
    /// The authenticated Noise transcript comparison confirmed on both endpoints.
    public let comparison: String
    public let pairedAt: Date
    /// Where to reach the control plane for permission refresh and revocation.
    public let controlPlane: URL
    /// Short-lived credential for control-plane calls. Never sent to a gateway.
    public var accessToken: String?

    public init(
        deviceId: String,
        name: String,
        devicePublicKey: String,
        mac: PairedMac,
        permission: DevicePermission,
        revoked: Bool = false,
        comparison: String,
        pairedAt: Date = Date(),
        controlPlane: URL,
        accessToken: String? = nil
    ) {
        self.deviceId = deviceId
        self.name = name
        self.devicePublicKey = devicePublicKey
        self.mac = mac
        self.permission = permission
        self.revoked = revoked
        self.comparison = comparison
        self.pairedAt = pairedAt
        self.controlPlane = controlPlane
        self.accessToken = accessToken
    }

    /// Whether this phone may still connect.
    public var isActive: Bool { !revoked }

    /// The bearer token signaling calls need. A pairing that never received
    /// one cannot reach the control plane and has to be made again.
    public func signalingAccessToken() throws -> String {
        guard let accessToken, !accessToken.isEmpty else {
            throw ControlPlaneError.rejected(
                "This pairing has no control-plane credential. Pair again from a new code on your Mac."
            )
        }
        return accessToken
    }

    /// The Mac's control-plane id used for Remote Link admission.
    public func signalingMacDeviceId() throws -> String {
        mac.deviceId
    }

    /// Applies a current grant reported by the Remote Link control plane,
    /// using the same unknown-value degrade as `PairingConfirmation.Device`.
    public func updating(permission: DevicePermission) -> PairedDeviceRecord {
        var next = self
        next.permission = permission
        return next
    }
}

/// Where the paired-device record lives between launches.
public protocol PairedDeviceStoring: Sendable {
    func load() throws -> PairedDeviceRecord?
    func save(_ record: PairedDeviceRecord) throws
    func clear() throws
}

/// Keychain-backed storage, used by the app.
public struct KeychainPairedDeviceStore: PairedDeviceStoring {
    private let item: DeviceKeychainItem

    public init(
        service: String = "dev.cooperativ.latch.mobile",
        account: String = "paired-device"
    ) {
        self.item = DeviceKeychainItem(service: service, account: account)
    }

    public func load() throws -> PairedDeviceRecord? {
        guard let data = try item.readData() else { return nil }
        return try? JSONDecoder().decode(PairedDeviceRecord.self, from: data)
    }

    public func save(_ record: PairedDeviceRecord) throws {
        let data = try JSONEncoder().encode(record)
        // Rewritten rather than updated so the token and the identity it
        // belongs to always land as one value.
        try item.write(data)
    }

    public func clear() throws {
        try item.delete()
    }
}

/// In-memory storage, for tests and previews.
public final class MemoryPairedDeviceStore: PairedDeviceStoring, @unchecked Sendable {
    private let lock = NSLock()
    private var record: PairedDeviceRecord?

    public init(record: PairedDeviceRecord? = nil) {
        self.record = record
    }

    public func load() throws -> PairedDeviceRecord? {
        lock.lock()
        defer { lock.unlock() }
        return record
    }

    public func save(_ record: PairedDeviceRecord) throws {
        lock.lock()
        defer { lock.unlock() }
        self.record = record
    }

    public func clear() throws {
        lock.lock()
        defer { lock.unlock() }
        record = nil
    }
}

// MARK: - Several Macs

/// Every Mac this phone is paired with, and the one it is using.
///
/// A pairing is identified by the Mac's pinned public key, so there is at most
/// one per Mac.
public struct PairedDeviceCollection: Codable, Equatable, Sendable {
    /// In the order they were paired.
    public private(set) var records: [PairedDeviceRecord]
    private var selectedMacKey: String?

    public init(records: [PairedDeviceRecord] = [], selectedMacKey: String? = nil) {
        self.records = records
        self.selectedMacKey = selectedMacKey
    }

    /// The pairing in use. There is always one while any pairing is saved.
    public var selected: PairedDeviceRecord? {
        selectedMacKey.flatMap { self[$0] } ?? records.first(where: \.isActive) ?? records.first
    }

    public subscript(macPublicKey: String) -> PairedDeviceRecord? {
        records.first { $0.mac.publicKey == macPublicKey }
    }

    /// Returns whether there is a pairing with that Mac to select.
    @discardableResult
    public mutating func select(_ macPublicKey: String) -> Bool {
        guard self[macPublicKey] != nil else { return false }
        selectedMacKey = macPublicKey
        return true
    }

    /// Adds a pairing, or replaces the one with the same Mac in place.
    public mutating func save(_ record: PairedDeviceRecord) {
        if let index = records.firstIndex(where: { $0.mac.publicKey == record.mac.publicKey }) {
            records[index] = record
        } else {
            records.append(record)
        }
    }

    public mutating func remove(_ macPublicKey: String) {
        records.removeAll { $0.mac.publicKey == macPublicKey }
        if selectedMacKey == macPublicKey { selectedMacKey = nil }
    }
}

/// Where the paired Macs live between launches.
public protocol PairedDeviceCollectionStoring: Sendable {
    func load() throws -> PairedDeviceCollection
    func save(_ collection: PairedDeviceCollection) throws
}

/// Keychain-backed storage for several Macs, used by the app. One item holds
/// them all, so the list and the selection always change together.
public struct KeychainPairedDeviceCollectionStore: PairedDeviceCollectionStoring {
    private let item: DeviceKeychainItem
    /// The record a build that kept one pairing left behind.
    private let single: KeychainPairedDeviceStore

    public init(
        service: String = "dev.cooperativ.latch.mobile",
        account: String = "paired-devices"
    ) {
        item = DeviceKeychainItem(service: service, account: account)
        single = KeychainPairedDeviceStore(service: service)
    }

    public func load() throws -> PairedDeviceCollection {
        guard let data = try item.readData() else {
            return PairedDeviceCollection(records: try single.load().map { [$0] } ?? [])
        }
        return (try? JSONDecoder().decode(PairedDeviceCollection.self, from: data)) ?? PairedDeviceCollection()
    }

    public func save(_ collection: PairedDeviceCollection) throws {
        try item.write(JSONEncoder().encode(collection))
        // Superseded. Left behind, it would keep a bearer token on the phone
        // after that Mac was unpaired.
        try single.clear()
    }
}

/// In-memory storage for several Macs, for tests and previews.
public final class MemoryPairedDeviceCollectionStore: PairedDeviceCollectionStoring, @unchecked Sendable {
    private let lock = NSLock()
    private var collection: PairedDeviceCollection

    public init(_ collection: PairedDeviceCollection = PairedDeviceCollection()) { self.collection = collection }

    public func load() throws -> PairedDeviceCollection { lock.withLock { collection } }
    public func save(_ collection: PairedDeviceCollection) throws { lock.withLock { self.collection = collection } }
}

/// A one-pairing store seen as a collection, for callers that keep one
/// `PairingModel` per Mac.
struct SinglePairedDeviceCollectionStore: PairedDeviceCollectionStoring {
    let store: any PairedDeviceStoring

    func load() throws -> PairedDeviceCollection {
        PairedDeviceCollection(records: try store.load().map { [$0] } ?? [])
    }

    func save(_ collection: PairedDeviceCollection) throws {
        if let record = collection.selected { try store.save(record) } else { try store.clear() }
    }
}
