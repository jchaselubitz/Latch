import CryptoKit
import Foundation

/// What a sealed attention alert says, once opened on this phone.
///
/// The Mac seals it with HPKE (DHKEM X25519/HKDF-SHA256, HKDF-SHA256,
/// ChaCha20-Poly1305) to this device's notification key, binding it to the
/// alert's event id; the control plane forwards the bytes without being able
/// to read them. See `crates/latch/src/cli/serve/attention/seal.rs`, whose
/// `interop` vector `AttentionPayloadTests` also opens.
public struct AttentionPayload: Decodable, Equatable, Sendable {
    public enum Kind: String, Decodable, Sendable {
        /// The agent is waiting on a permission, a question, or input.
        case approval
        /// The agent finished its turn.
        case completion
    }

    /// Session id, which a tap opens.
    public let sessionID: String
    /// Session name.
    public let name: String
    /// Session title, when it has one.
    public let title: String?
    public let kind: Kind
    public let requestKind: String?
    public let appName: String?
    /// Background tasks a completed turn left running; nil when none were.
    public let backgroundTasks: UInt32?
    /// Incident id (`inc_…`) of an incident alert; nil on a transition alert.
    public let incidentID: String?
    /// Incident category code (`needs_input`, `sign_in_required`, …) of an
    /// incident alert. A code this build does not know reads as generic.
    public let category: String?
    /// Unix seconds after which the alert is stale and is not shown.
    public let expiresAt: UInt64?

    enum CodingKeys: String, CodingKey {
        case version = "v"
        case sessionID = "s"
        case name = "n"
        case title = "t"
        case kind = "k"
        case requestKind = "r"
        case appName = "a"
        case backgroundTasks = "b"
        case incidentID = "i"
        case category = "c"
        case expiresAt = "x"
    }

    public init(sessionID: String, name: String, title: String?, kind: Kind, requestKind: String? = nil, appName: String? = nil, backgroundTasks: UInt32? = nil, incidentID: String? = nil, category: String? = nil, expiresAt: UInt64? = nil) {
        self.sessionID = sessionID
        self.name = name
        self.title = title
        self.kind = kind
        self.requestKind = requestKind
        self.appName = appName
        self.backgroundTasks = backgroundTasks
        self.incidentID = incidentID
        self.category = category
        self.expiresAt = expiresAt
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        // The Mac seals every payload as version 2 (incident alerts add `i`,
        // `c` and `x`); version 1 is still accepted for alerts sealed by an
        // older Mac. Anything newer is refused.
        guard Self.supportedVersions.contains(try container.decode(Int.self, forKey: .version)) else {
            throw AttentionPayloadError.unsupportedVersion
        }
        sessionID = try container.decode(String.self, forKey: .sessionID)
        name = try container.decode(String.self, forKey: .name)
        title = try container.decodeIfPresent(String.self, forKey: .title)
        kind = try container.decode(Kind.self, forKey: .kind)
        requestKind = try container.decodeIfPresent(String.self, forKey: .requestKind)
        appName = try container.decodeIfPresent(String.self, forKey: .appName)
        backgroundTasks = try? container.decodeIfPresent(UInt32.self, forKey: .backgroundTasks)
        incidentID = try? container.decodeIfPresent(String.self, forKey: .incidentID)
        category = try? container.decodeIfPresent(String.self, forKey: .category)
        expiresAt = try? container.decodeIfPresent(UInt64.self, forKey: .expiresAt)
    }

    /// Payload versions this build opens.
    public static let supportedVersions: Set<Int> = [1, 2]

    /// Whether the alert is past its expiry at `now` (Unix seconds). An
    /// alert without one never expires here.
    public func isExpired(now: UInt64) -> Bool {
        expiresAt.map { now >= $0 } ?? false
    }

    /// HPKE `info`, identical to the Mac's.
    public static let info = Data("latch-attention/v1".utf8)
    /// Upper bound on a sealed payload, mirroring the control plane's.
    public static let maxSealedHexLength = 2048

    /// Opens `sealedHex` — the encapsulated key followed by the ciphertext —
    /// for `eventID` with this device's notification key.
    public static func open(
        sealedHex: String,
        eventID: String,
        privateKey: Curve25519.KeyAgreement.PrivateKey
    ) throws -> AttentionPayload {
        guard sealedHex.count <= maxSealedHexLength, let wire = Data(hex: sealedHex), wire.count > 32 + 16 else {
            throw AttentionPayloadError.malformed
        }
        let encapsulatedKey = wire.prefix(32)
        let ciphertext = wire.dropFirst(32)
        var recipient = try HPKE.Recipient(
            privateKey: privateKey,
            ciphersuite: .Curve25519_SHA256_ChachaPoly,
            info: info,
            encapsulatedKey: Data(encapsulatedKey)
        )
        let plaintext = try recipient.open(Data(ciphertext), authenticating: Data(eventID.utf8))
        return try JSONDecoder().decode(AttentionPayload.self, from: plaintext)
    }

    /// Opens an alert with whichever of `candidates` it was sealed to, and
    /// says which Mac that key was given to.
    public static func open(
        sealedHex: String,
        eventID: String,
        candidates: [NotificationKeyRing.Candidate]
    ) -> (payload: AttentionPayload, macPublicKey: String?)? {
        for candidate in candidates {
            if let payload = try? open(sealedHex: sealedHex, eventID: eventID, privateKey: candidate.key) {
                return (payload, candidate.macPublicKey)
            }
        }
        return nil
    }
}

public enum AttentionPayloadError: Error, Equatable {
    case malformed
    case unsupportedVersion
}

extension Data {
    /// Lowercase or uppercase hex, even length; nil otherwise.
    init?(hex: String) {
        guard hex.count % 2 == 0 else { return nil }
        var bytes = [UInt8]()
        bytes.reserveCapacity(hex.count / 2)
        var index = hex.startIndex
        while index < hex.endIndex {
            let next = hex.index(index, offsetBy: 2)
            guard let byte = UInt8(hex[index..<next], radix: 16) else { return nil }
            bytes.append(byte)
            index = next
        }
        self.init(bytes)
    }

    var lowercaseHex: String { map { String(format: "%02x", $0) }.joined() }
}
