import Foundation
import LatchRemoteLinkCore

/// QR-only inputs for Remote Link v1 enrollment. The admission code selects
/// one provisional service record; the independent 256-bit secret binds the
/// Noise transcript and is never sent to that service.
public struct PairingPayload: Equatable, Sendable {
    public static let supportedFormatVersion = 1
    static let maximumLifetime: TimeInterval = 5 * 60
    static let clockSkew: TimeInterval = 60

    public let version: Int
    public let controlPlane: URL
    public let enrollmentId: String
    public let hostPublicKey: String
    public let admissionCode: String
    public let enrollmentSecret: String
    public let expiresAt: Date
    public let macName: String

    public func remainingLifetime(now: Date = Date()) -> TimeInterval {
        expiresAt.timeIntervalSince(now)
    }

    public var redactedDescription: String {
        "enrollment \(HexCoding.abbreviate(enrollmentId)) for Mac \(HexCoding.abbreviate(hostPublicKey))"
    }
}

public enum PairingPayloadError: Error, Equatable, Sendable {
    case notPairingMaterial
    case unsupportedFormat(found: Int, supported: Int)
    case malformedField(String)
    case expired(by: TimeInterval)
    case implausibleLifetime

    public var message: String {
        switch self {
        case .notPairingMaterial: return "That is not a Latch Remote Link code."
        case .unsupportedFormat(let found, let supported):
            return "This code is version \(found); this app understands \(supported). Update Latch on both devices."
        case .malformedField(let field):
            return "This code is damaged: \(field) is missing or invalid."
        case .expired(let by):
            return "This code expired \(max(Int(by.rounded()), 1)) seconds ago. Show a new one on your Mac."
        case .implausibleLifetime:
            return "This code lasts longer than Remote Link allows. Do not use it."
        }
    }
}

extension PairingPayload {
    public static func parse(_ scanned: String, now: Date = Date()) throws -> PairingPayload {
        let trimmed = scanned.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let data = trimmed.data(using: .utf8),
              let probe = try? JSONDecoder().decode(VersionProbe.self, from: data)
        else { throw PairingPayloadError.notPairingMaterial }
        let version = probe.version
        guard version == supportedFormatVersion else {
            throw PairingPayloadError.unsupportedFormat(found: version, supported: supportedFormatVersion)
        }
        let document = try decodeDocument(data)
        guard let controlPlane = URL(string: document.controlPlane),
              ControlPlaneAddress.isPermitted(controlPlane)
        else { throw PairingPayloadError.malformedField("controlPlane") }
        let enrollmentId = document.enrollmentId
        guard enrollmentId.range(of: #"^enr_[0-9a-f]{32}$"#, options: .regularExpression) != nil else {
            throw PairingPayloadError.malformedField("enrollmentId")
        }
        let hostPublicKey = try hex(document.hostPublicKey, "hostPublicKey", bytes: 32)
        let admissionCode = document.admissionCode
        guard admissionCode.range(of: #"^enr_[0-9a-f]{32}\.[0-9a-f]{64}$"#, options: .regularExpression) != nil,
              admissionCode.hasPrefix(enrollmentId + ".") else {
            throw PairingPayloadError.malformedField("admissionCode")
        }
        let enrollmentSecret = try hex(document.enrollmentSecret, "enrollmentSecret", bytes: 32)
        let macName = document.macName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !macName.isEmpty, macName.count <= 80,
              macName.rangeOfCharacter(from: .controlCharacters) == nil else {
            throw PairingPayloadError.malformedField("macName")
        }
        let payload = PairingPayload(
            version: version,
            controlPlane: controlPlane,
            enrollmentId: enrollmentId,
            hostPublicKey: hostPublicKey,
            admissionCode: admissionCode,
            enrollmentSecret: enrollmentSecret,
            expiresAt: Date(timeIntervalSince1970: TimeInterval(document.expiresAt)),
            macName: macName
        )
        try payload.checkLifetime(now: now)
        return payload
    }

    public func checkLifetime(now: Date = Date()) throws {
        let remaining = remainingLifetime(now: now)
        guard remaining > 0 else { throw PairingPayloadError.expired(by: -remaining) }
        guard remaining <= Self.maximumLifetime + Self.clockSkew else {
            throw PairingPayloadError.implausibleLifetime
        }
    }

    /// Read first and alone, so a document of another version is reported as
    /// such rather than as whichever of its fields this build cannot read.
    private struct VersionProbe: Decodable {
        let version: Int
    }

    /// The Mac's document, with a missing or mistyped field reported by name.
    private static func decodeDocument(_ data: Data) throws -> PairingDocument {
        do {
            return try JSONDecoder().decode(PairingDocument.self, from: data)
        } catch DecodingError.keyNotFound(let key, _) {
            throw PairingPayloadError.malformedField(key.stringValue)
        } catch DecodingError.typeMismatch(_, let context),
                DecodingError.valueNotFound(_, let context),
                DecodingError.dataCorrupted(let context) {
            throw PairingPayloadError.malformedField(context.codingPath.first?.stringValue ?? "document")
        } catch {
            throw PairingPayloadError.notPairingMaterial
        }
    }

    private static func hex(_ value: String, _ name: String, bytes: Int) throws -> String {
        guard HexCoding.isKey(value, bytes: bytes) else {
            throw PairingPayloadError.malformedField(name)
        }
        return value.lowercased()
    }
}
