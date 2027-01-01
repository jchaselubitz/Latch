import Foundation

/// Lowercase hex, which is how every key in the remote-access contract is
/// spelled on the wire and in the Mac's pairing records.
public enum HexCoding {
    public static func encode(_ bytes: Data) -> String {
        bytes.map { String(format: "%02x", $0) }.joined()
    }

    /// Decodes an even-length hex string, rejecting anything else. Uppercase
    /// is accepted on the way in because a QR code is not ours to police.
    public static func decode(_ value: String) -> Data? {
        guard value.count % 2 == 0 else { return nil }
        var bytes = Data(capacity: value.count / 2)
        var high: UInt8?
        for character in value.utf8 {
            guard let nibble = nibble(character) else { return nil }
            if let start = high {
                bytes.append(start << 4 | nibble)
                high = nil
            } else {
                high = nibble
            }
        }
        return high == nil ? bytes : nil
    }

    /// Whether a string is hex of exactly `bytes` bytes.
    public static func isKey(_ value: String, bytes: Int) -> Bool {
        value.count == bytes * 2 && decode(value) != nil
    }

    /// `a1b2…9f8e`, for showing a key to a person.
    public static func abbreviate(_ value: String) -> String {
        guard value.count > 12 else { return value }
        return "\(value.prefix(4))…\(value.suffix(4))"
    }

    private static func nibble(_ byte: UInt8) -> UInt8? {
        switch byte {
        case UInt8(ascii: "0")...UInt8(ascii: "9"): return byte - UInt8(ascii: "0")
        case UInt8(ascii: "a")...UInt8(ascii: "f"): return byte - UInt8(ascii: "a") + 10
        case UInt8(ascii: "A")...UInt8(ascii: "F"): return byte - UInt8(ascii: "A") + 10
        default: return nil
        }
    }
}
