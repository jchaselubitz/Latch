import Darwin
import Foundation

/// The alert-only forwarding credential the headless owner reads while Latch
/// Desktop is closed. The contract is section 1a of
/// `docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md`; the reader is
/// `ForwardingCredentialFile` in the `latch` crate. Only the forwarding
/// token is ever written here, never the host device or account token.
struct ForwardingCredentialFile: Sendable {
    static let name = "attention-forwarder.credential"
    private static let temporaryPrefix = ".\(name)."
    private static let maxBytes = 8 * 1024

    /// The Latch home (`~/.latch`), which holds `remote-access/`.
    let home: URL

    /// `LATCH_HOME` when set, as for every `latch` command Desktop runs.
    static func defaultHome(environment: [String: String] = ProcessInfo.processInfo.environment) -> URL {
        if let configured = environment["LATCH_HOME"], !configured.isEmpty {
            return URL(fileURLWithPath: configured, isDirectory: true)
        }
        return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".latch", isDirectory: true)
    }

    init(home: URL = ForwardingCredentialFile.defaultHome()) {
        self.home = home
    }

    private var directory: URL { home.appendingPathComponent("remote-access", isDirectory: true) }
    var url: URL { directory.appendingPathComponent(Self.name) }

    var exists: Bool {
        var info = stat()
        return lstat(url.path, &info) == 0
    }

    private struct Stored: Codable {
        let version: Int
        let address: String
        let token: String
    }

    static func isForwardingToken(_ token: String) -> Bool {
        token.range(of: #"\Aafc_[0-9a-f]{32}\.[0-9a-f]{64}\z"#, options: .regularExpression) != nil
    }

    /// Whether the headless reader would accept the file, for this address.
    func isUsable(address: String) -> Bool {
        guard mode(of: directory.path, type: S_IFDIR) == 0o700,
              mode(of: url.path, type: S_IFREG) == 0o600,
              let data = try? Data(contentsOf: url), data.count <= Self.maxBytes,
              let stored = try? JSONDecoder().decode(Stored.self, from: data) else { return false }
        return stored.version == 1 && stored.address == address && Self.isForwardingToken(stored.token)
    }

    /// Permission bits of an entry of the expected type that this user owns.
    /// Symlinks are never followed.
    private func mode(of path: String, type: mode_t) -> mode_t? {
        var info = stat()
        guard lstat(path, &info) == 0, info.st_mode & S_IFMT == type, info.st_uid == geteuid() else { return nil }
        return info.st_mode & 0o7777
    }

    /// Writes a `0600` temporary file, syncs it, and renames it over the
    /// final name, inside a `0700` directory.
    func write(address: String, token: String) throws {
        guard Self.isForwardingToken(token) else {
            throw ControlPlaneHostError.malformedResponse("the alert credential has an unexpected shape")
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        let data = try encoder.encode(Stored(version: 1, address: address, token: token))
        try prepareDirectory()

        let temporary = directory.appendingPathComponent("\(Self.temporaryPrefix)\(UUID().uuidString).tmp")
        let descriptor = open(temporary.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, mode_t(0o600))
        guard descriptor >= 0 else { throw failure("create") }
        var renamed = false
        defer {
            close(descriptor)
            if !renamed { unlink(temporary.path) }
        }
        // The process umask must not decide the mode.
        guard fchmod(descriptor, 0o600) == 0 else { throw failure("protect") }
        try data.withUnsafeBytes { buffer in
            var offset = 0
            while offset < buffer.count {
                let written = Darwin.write(descriptor, buffer.baseAddress! + offset, buffer.count - offset)
                if written < 0, errno == EINTR { continue }
                guard written > 0 else { throw failure("write") }
                offset += written
            }
        }
        guard fsync(descriptor) == 0 else { throw failure("sync") }
        guard rename(temporary.path, url.path) == 0 else { throw failure("install") }
        renamed = true
    }

    private func prepareDirectory() throws {
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700]
        )
        guard let current = mode(of: directory.path, type: S_IFDIR) else { throw failure("use the directory for") }
        if current != 0o700, chmod(directory.path, 0o700) != 0 { throw failure("protect the directory of") }
    }

    /// Removes the file and any temporary file an interrupted write left.
    func delete() {
        unlink(url.path)
        let entries = (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []
        for entry in entries where entry.hasPrefix(Self.temporaryPrefix) {
            unlink(directory.appendingPathComponent(entry).path)
        }
    }

    /// Whether the headless forwarder reported, after `date`, that the
    /// control plane refused the credential.
    func headlessRejected(after date: Date?) -> Bool {
        struct Status: Decodable {
            let state: String
            let updatedAt: UInt64
        }
        let path = directory.appendingPathComponent("runtime/attention-forwarder-status.json")
        guard let data = try? Data(contentsOf: path),
              let status = try? JSONDecoder().decode(Status.self, from: data),
              status.state == "credential_rejected" else { return false }
        guard let date else { return true }
        return Double(status.updatedAt) > date.timeIntervalSince1970
    }

    private func failure(_ step: String) -> ControlPlaneHostError {
        .storage("could not \(step) the alert credential file (errno \(errno))")
    }
}

/// Whether phone alerts keep arriving once Latch Desktop quits.
enum HeadlessAlerts: Equatable, Sendable {
    case continuing
    case stopped(String)

    var line: String {
        switch self {
        case .continuing: return "Alerts continue when Latch Desktop is closed: yes"
        case .stopped(let reason): return "Alerts continue when Latch Desktop is closed: no — \(reason)"
        }
    }

    /// One plain reason for a failed mint. Never includes a server response.
    static func reason(for error: Error) -> String {
        switch error as? ControlPlaneHostError {
        case .notConfigured:
            return "this Mac is not enrolled with a control plane yet"
        case .http(401, _, _):
            return "the control plane no longer recognizes this Mac; pair a device again"
        case .http(404, _, _):
            return "the control plane does not support it yet"
        case .http(let status, _, _):
            return "the control plane refused the alert credential (\(status))"
        case .transport:
            return "the control plane is unreachable"
        case .storage(let detail):
            return detail
        default:
            return "the control plane sent an unexpected response"
        }
    }
}
