import Foundation

/// Parses the RFC 3339 / ISO-8601 timestamps the remote-access contract writes.
///
/// The Mac emits them with or without fractional seconds, and with a fraction
/// of any length, so no single formatter configuration reads them all.
public enum ContractDate {
    public static func parse(_ text: String) -> Date? {
        let formatter = ISO8601DateFormatter()
        if let date = formatter.date(from: text) { return date }
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = formatter.date(from: text) { return date }
        // A fraction longer than the formatter takes: drop it and read whole seconds.
        let whole = text.replacingOccurrences(of: #"\.[0-9]+Z$"#, with: "Z", options: .regularExpression)
        return try? Date.ISO8601FormatStyle().parse(whole)
    }
}
