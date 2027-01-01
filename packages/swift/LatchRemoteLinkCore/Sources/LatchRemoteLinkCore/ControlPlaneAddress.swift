import Foundation

/// The one rule for which control-plane addresses either app will talk to.
public enum ControlPlaneAddress {
    /// Whether `url` may be used as a control-plane address: `https` to any
    /// host, or plain `http` only to this machine (127.0.0.0/8, `localhost` in
    /// any case, or `::1`). The host must be present and non-empty.
    public static func isPermitted(_ url: URL) -> Bool {
        guard let scheme = url.scheme?.lowercased(),
              let host = url.host, !host.isEmpty else { return false }
        switch scheme {
        case "https": return true
        case "http": return isLoopback(host)
        default: return false
        }
    }

    /// Whether `host` names this machine.
    public static func isLoopback(_ host: String) -> Bool {
        let lowered = host.lowercased()
        if lowered == "localhost" || lowered == "::1" || lowered == "[::1]" { return true }
        let octets = host.split(separator: ".", omittingEmptySubsequences: false)
        return octets.count == 4 && octets.first == "127"
            && octets.allSatisfy { UInt8($0) != nil }
    }
}
