import Foundation

/// Reduces a device's own name to one the control plane will accept.
///
/// The service takes letters, digits, spaces, and `. _ ' ( ) -`, up to 64
/// characters, and answers anything else with a 400. A phone called
/// "Jake’s iPhone" — with the typographic apostrophe iOS puts there — would
/// otherwise fail pairing with a message about the control plane rather than
/// about the name, so the name is fixed here instead.
public enum DeviceName {
    /// The bounds one app applies. They differ because the Mac checks a
    /// phone's name again, by UTF-8 size, and nothing checks the Mac's.
    public struct Policy: Equatable, Sendable {
        public let maxCharacters: Int?
        public let maxScalars: Int?
        public let maxUTF8Bytes: Int?
        /// Whether a combining mark that has no precomposed form is kept.
        public let keepsCombiningMarks: Bool

        /// The control plane counts 64 characters; the Mac refuses more than
        /// 80 UTF-8 bytes. Both bounds hold, or the Mac rejects the pairing.
        public static let phone = Policy(
            maxCharacters: 64, maxScalars: nil,
            maxUTF8Bytes: maxEnrollableNameBytes, keepsCombiningMarks: true
        )
        public static let mac = Policy(
            maxCharacters: nil, maxScalars: 64,
            maxUTF8Bytes: nil, keepsCombiningMarks: false
        )
    }

    /// Mirrors `MAX_DEVICE_NAME_BYTES` on the Mac and
    /// `fixtures/remote-link/v1/device-names.json`.
    public static let maxEnrollableNameBytes = 80

    private static let allowed = CharacterSet.letters
        .union(.decimalDigits)
        .union(CharacterSet(charactersIn: " ._'()-"))
    private static let allowedWithoutMarks = allowed.subtracting(.nonBaseCharacters)

    /// Punctuation the platforms put in device names that the control plane's
    /// label set does not accept, mapped to the character it stands for.
    private static let punctuationFolding: [Character: Character] = [
        "\u{2018}": "'", "\u{2019}": "'", "\u{02BC}": "'", "\u{00B4}": "'", "`": "'",
        "\u{2013}": "-", "\u{2014}": "-", "\u{2212}": "-",
    ]

    /// Typographic punctuation is folded to its ASCII equivalent before
    /// anything is dropped, so "Jake’s iPhone" enrolls as "Jake's iPhone"
    /// rather than losing the character to a space. The name is composed first
    /// for the same reason: the service matches letters, and a decomposed
    /// accent is a combining mark rather than part of one.
    public static func enrollable(_ raw: String, policy: Policy, fallback: String) -> String {
        let allowed = policy.keepsCombiningMarks ? Self.allowed : allowedWithoutMarks
        let folded = String(
            raw.precomposedStringWithCanonicalMapping.map { punctuationFolding[$0] ?? $0 }
        )
        let cleaned = String(
            String.UnicodeScalarView(folded.unicodeScalars.map { allowed.contains($0) ? $0 : " " })
        )
        var bounded = cleaned
            .split(separator: " ", omittingEmptySubsequences: true)
            .joined(separator: " ")
        if let limit = policy.maxCharacters { bounded = String(bounded.prefix(limit)) }
        if let limit = policy.maxScalars {
            while bounded.unicodeScalars.count > limit { bounded.removeLast() }
        }
        if let limit = policy.maxUTF8Bytes {
            while bounded.utf8.count > limit { bounded.removeLast() }
        }
        let trimmed = bounded.trimmingCharacters(in: .whitespaces)
        return trimmed.isEmpty ? fallback : trimmed
    }
}
