import Foundation

/// The one-use Remote Link v1 enrollment document the Mac shows as a QR code
/// and the phone scans. It carries no host admission: that stays with the Mac.
///
/// This is only the wire shape. The phone validates every field after decoding.
public struct PairingDocument: Codable, Equatable, Sendable {
    public static let currentVersion = 1

    public let version: Int
    public let controlPlane: String
    public let enrollmentId: String
    public let hostPublicKey: String
    public let admissionCode: String
    public let enrollmentSecret: String
    public let expiresAt: UInt64
    public let macName: String

    public init(
        version: Int = PairingDocument.currentVersion,
        controlPlane: String,
        enrollmentId: String,
        hostPublicKey: String,
        admissionCode: String,
        enrollmentSecret: String,
        expiresAt: UInt64,
        macName: String
    ) {
        self.version = version
        self.controlPlane = controlPlane
        self.enrollmentId = enrollmentId
        self.hostPublicKey = hostPublicKey
        self.admissionCode = admissionCode
        self.enrollmentSecret = enrollmentSecret
        self.expiresAt = expiresAt
        self.macName = macName
    }

    /// The document as the QR code spells it: compact JSON with sorted keys.
    public func encodedString() throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        return String(decoding: try encoder.encode(self), as: UTF8.self)
    }
}
