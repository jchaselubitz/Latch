import Foundation

/// The grant the Mac enforces before every proxied action.
enum DevicePermission: String, Codable, CaseIterable, Identifiable, Sendable {
    case observe
    case interact
    case control

    var id: String { rawValue }

    var label: String {
        switch self {
        case .observe: return "Observe"
        case .interact: return "Control"
        case .control: return "Control + Terminal"
        }
    }

    var detail: String {
        switch self {
        case .observe: return "Read sessions, conversations, and events."
        case .interact: return "Also send messages and resolve prompts."
        case .control: return "Control sessions and open the terminal."
        }
    }

    func permits(_ required: DevicePermission) -> Bool { rank >= required.rank }

    private var rank: Int {
        switch self {
        case .observe: return 0
        case .interact: return 1
        case .control: return 2
        }
    }
}

/// Content-free owner status from `latch remote-access status --json`.
struct RemoteAccessStatus: Codable, Equatable, Sendable {
    let formatVersion: Int
    let enabled: Bool
    let deviceID: String?
    let publicKey: String?
    let keyGeneration: UInt64?
    let pairedDevices: Int
    let revokedDevices: Int

    enum CodingKeys: String, CodingKey {
        case formatVersion, enabled, publicKey, keyGeneration, pairedDevices, revokedDevices
        case deviceID = "deviceId"
    }

    static let unavailable = RemoteAccessStatus(
        formatVersion: 1,
        enabled: false,
        deviceID: nil,
        publicKey: nil,
        keyGeneration: nil,
        pairedDevices: 0,
        revokedDevices: 0
    )
}

struct RemoteDevice: Codable, Identifiable, Equatable, Sendable {
    var id: String { deviceID }
    let deviceID: String
    let name: String
    let permission: DevicePermission
    let revoked: Bool
    let grantRevision: UInt64
    let controlPlaneDeviceID: String?

    enum CodingKeys: String, CodingKey {
        case name, permission, revoked, grantRevision
        case deviceID = "deviceId"
        case controlPlaneDeviceID = "controlPlaneDeviceId"
    }

    var allowsTerminal: Bool { permission == .control }
    var permissionWithoutTerminal: DevicePermission {
        permission == .control ? .interact : permission
    }
}

enum RemotePairingProgress: Equatable, Sendable {
    case idle
    case waiting
    case comparing(name: String, permission: DevicePermission, code: String)
    case enrolled(name: String)
    case failed(String)
}

/// What the owner is asked to approve, split so the peer-chosen device name and
/// the requested grant are rendered as separate labeled rows. The name is text
/// the phone controls; the access row is text only the Mac chooses, and the two
/// are never interpolated into one sentence.
struct RemotePairingApproval: Equatable, Sendable {
    let deviceName: String
    let permission: DevicePermission
    let comparison: String

    var accessRequested: String { permission.label }
    var accessDetail: String { permission.detail }
}

extension RemotePairingProgress {
    var approval: RemotePairingApproval? {
        guard case .comparing(let name, let permission, let code) = self else { return nil }
        return RemotePairingApproval(deviceName: name, permission: permission, comparison: code)
    }
}

/// One-use enrollment document displayed as a QR code. The host admission is
/// kept out of the QR and inherited only by the Mac helper.
struct RemoteEnrollmentMaterial: Identifiable, Equatable, Sendable {
    var id: String { enrollmentID }

    let enrollmentID: String
    let enrollmentSecret: String
    let hostPublicKey: String
    let admissionCode: String
    let hostAdmission: String
    let relayURL: String
    let expiresAt: UInt64
    let controlPlane: String
    let macName: String

    var expiryDate: Date { Date(timeIntervalSince1970: TimeInterval(expiresAt)) }

    func pairingDocument() throws -> String {
        struct QRDocument: Encodable {
            let version = 1
            let controlPlane: String
            let enrollmentId: String
            let hostPublicKey: String
            let admissionCode: String
            let enrollmentSecret: String
            let expiresAt: UInt64
            let macName: String
        }
        let document = QRDocument(
            controlPlane: controlPlane,
            enrollmentId: enrollmentID,
            hostPublicKey: hostPublicKey,
            admissionCode: admissionCode,
            enrollmentSecret: enrollmentSecret,
            expiresAt: expiresAt,
            macName: macName
        )
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        return String(decoding: try encoder.encode(document), as: UTF8.self)
    }
}

struct RemoteEnrollmentPending: Decodable, Equatable, Sendable {
    let type: String
    let version: Int
    let enrollmentId: String
    let provisionalDeviceId: String
    let controllerPublicKey: String
    let name: String
    let permission: DevicePermission
    let comparison: String
}

struct RemoteAuditEvent: Codable, Identifiable, Equatable, Sendable {
    var id: String { "\(timestamp)-\(event)-\(deviceID ?? "")-\(result)" }
    let timestamp: UInt64
    let event: String
    let deviceID: String?
    let result: String

    enum CodingKeys: String, CodingKey {
        case timestamp, event, result
        case deviceID = "deviceId"
    }

    var date: Date { Date(timeIntervalSince1970: TimeInterval(timestamp)) }
    var isSecurityRelevant: Bool { Self.securityEvents.contains(event) || result != "ok" }
    private static let securityEvents: Set<String> = [
        "remote_access_enabled", "remote_access_disabled", "enrollment_authorized",
        "device_revoked", "device_key_rotated", "permission_granted", "connection_rejected",
    ]
    var summary: String { event.replacingOccurrences(of: "_", with: " ").capitalized }
}

/// One spooled attention event from `latch remote-access attention-events`.
struct RemoteAttentionEvent: Codable, Equatable, Identifiable, Sendable {
    var id: String { eventID }
    let eventID: String
    let deviceID: String
    let kind: String
    let createdAt: UInt64
    /// HPKE ciphertext the gateway sealed to the phone's notification key, as
    /// hex. Forwarded untouched; neither Desktop nor the control plane can
    /// read it. Absent when the phone registered no key.
    var sealed: String? = nil
    /// Opaque incident id of an incident alert, which the control plane uses
    /// as the APNs collapse id. Absent on transition alerts.
    var incidentID: String? = nil
    /// Unix seconds after which an incident alert is stale and is not sent.
    var expiresAt: UInt64? = nil

    enum CodingKeys: String, CodingKey {
        case kind, createdAt, sealed, expiresAt
        case eventID = "eventId"
        case deviceID = "deviceId"
        case incidentID = "incidentId"
    }

    /// Whether the entry is past its expiry at `now` (Unix seconds).
    func isExpired(now: UInt64) -> Bool {
        expiresAt.map { now >= $0 } ?? false
    }
}

/// Where one helper's link is, as the helper reports it.
enum HelperLinkStatus: String, Equatable, Sendable {
    case lanReady = "lan_ready"
    case connecting
    case waitingForPeer = "waiting_for_peer"
    case authenticating
    case ready
    case linkClosed = "link_closed"
    case offline

    var isConnected: Bool { self == .ready }

    var label: String {
        switch self {
        case .lanReady, .connecting: return "Connecting to relay"
        case .waitingForPeer: return "Waiting for phone"
        case .authenticating: return "Authenticating"
        case .ready: return "Connected"
        case .linkClosed: return "Disconnected"
        case .offline: return "Relay unavailable"
        }
    }

    /// What a device row shows before its helper has reported any status.
    static let notConnectedLabel = "Not connected"
}

enum RemoteAccessPhase: Equatable, Sendable {
    case off
    case starting
    case onlineRelay(peers: Int)
    case failed(String)
}
