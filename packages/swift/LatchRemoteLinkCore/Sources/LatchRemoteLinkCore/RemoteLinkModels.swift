import Foundation

/// The control plane's current projection of an authenticated peer link.
public struct RemoteLinkDirectoryEntry: Decodable, Equatable, Sendable {
    public let version: Int
    public let linkId: String
    public let peerDeviceId: String
    public let peerPublicKey: String
    /// The grant as sent. Kept raw so that one entry with a permission this
    /// build does not know cannot fail the whole directory.
    public let permission: String
    public let grantRevision: UInt64

    /// The grant, or nil when this build does not know it.
    public var devicePermission: DevicePermission? { DevicePermission(rawValue: permission) }

    public init(
        version: Int,
        linkId: String,
        peerDeviceId: String,
        peerPublicKey: String,
        permission: String,
        grantRevision: UInt64
    ) {
        self.version = version
        self.linkId = linkId
        self.peerDeviceId = peerDeviceId
        self.peerPublicKey = peerPublicKey
        self.permission = permission
        self.grantRevision = grantRevision
    }
}

/// The short-lived admission needed to join one opaque relay session.
public struct RelayAdmission: Decodable, Equatable, Sendable {
    public let version: Int
    public let relayUrl: URL
    public let admission: String
    public let expiresAt: UInt64

    public init(version: Int, relayUrl: URL, admission: String, expiresAt: UInt64) {
        self.version = version
        self.relayUrl = relayUrl
        self.admission = admission
        self.expiresAt = expiresAt
    }
}

/// A signed extension for an already redeemed relay lease.
public struct RelayLeaseExtension: Decodable, Equatable, Sendable {
    public let leaseId: String
    public let expiresAt: UInt64
    public let claim: String

    public init(leaseId: String, expiresAt: UInt64, claim: String) {
        self.leaseId = leaseId
        self.expiresAt = expiresAt
        self.claim = claim
    }

    private enum CodingKeys: String, CodingKey {
        case leaseId, expiresAt
        case claim = "extension"
    }
}
