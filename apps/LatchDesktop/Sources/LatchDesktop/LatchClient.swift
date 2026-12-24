import Foundation
import LatchRemoteLinkCore
import LatchUninstallCore
import Darwin

actor LatchClient: AttentionCommands {
    static let supportedProtocolVersion: UInt32 = 2
    /// The first CLI release with provider-aware commit-message settings.
    /// Every release from here on also launches declared agents.
    static let minimumProductVersion = "0.2611190925.0"
    static let preferences = UserDefaults(suiteName: DesktopUninstall.preferenceDomain) ?? .standard
    static let installCommand = "curl -fsSL https://raw.githubusercontent.com/jchaselubitz/Latch/main/scripts/install-cli.sh | bash"

    nonisolated let executableURL: URL
    private let timeout: TimeInterval
    private let decoder = JSONDecoder()
    private let encoder = JSONEncoder()

    /// A management command competes with other local clients for the
    /// server, so a busy Mac can push a routine read past a tight deadline.
    /// The budget is generous because it exists to break a hang, not to pace
    /// a healthy call.
    static let defaultTimeout: TimeInterval = 20

    init(executableURL: URL = LatchClient.defaultExecutableURL(), timeout: TimeInterval = LatchClient.defaultTimeout) {
        self.executableURL = executableURL
        self.timeout = timeout
    }

    static func defaultExecutableURL() -> URL {
        if let configured = preferences.string(forKey: "latchExecutablePath"),
           !configured.isEmpty {
            return URL(fileURLWithPath: configured)
        }
        if let first = discoverExecutablePaths().first {
            return URL(fileURLWithPath: first)
        }
        return installURL
    }

    private static var installURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".local/bin/latch")
    }

    // Finder-launched apps can have a PATH that omits the installer's directory.
    static func discoverExecutablePaths(
        shell: String? = nil, activePath: String? = nil, installedPath: String = installURL.path
    ) -> [String] {
        let output = (try? shellLookup(shell ?? loginShell())) ?? ""
        return executablePaths(in: output, additionalPaths: [installedPath, activePath].compactMap { $0 })
    }

    private static func shellLookup(_ shell: String) throws -> String {
        let process = Process()
        let stdout = Pipe()
        process.executableURL = URL(fileURLWithPath: shell)
        process.arguments = ["-lc", "where latch"]
        process.standardOutput = stdout
        process.standardError = FileHandle.nullDevice
        try process.run()
        let output = stdout.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return process.terminationStatus == 0 ? String(decoding: output, as: UTF8.self) : ""
    }

    static func executablePaths(in whereOutput: String, additionalPaths: [String] = []) -> [String] {
        var seen = Set<String>()
        let paths = whereOutput.split(whereSeparator: \.isNewline).map(String.init)
        return (paths + additionalPaths).compactMap { line in
            let path = line.trimmingCharacters(in: .whitespacesAndNewlines)
            guard path.hasPrefix("/"),
                  FileManager.default.isExecutableFile(atPath: path),
                  seen.insert(path).inserted else { return nil }
            return path
        }
    }

    func validateCompatibility() throws -> CapabilitiesReport {
        let report: CapabilitiesReport = try request(["capabilities", "--json"])
        guard report.protocolVersion == Self.supportedProtocolVersion else {
            throw LatchClientError.incompatibleProtocol(
                expected: Self.supportedProtocolVersion,
                actual: report.protocolVersion,
                productVersion: report.productVersion
            )
        }
        guard let actual = ReleaseVersion(report.productVersion),
              let minimum = ReleaseVersion(Self.minimumProductVersion),
              actual >= minimum else {
            throw LatchClientError.incompatibleProduct(
                minimum: Self.minimumProductVersion,
                actual: report.productVersion
            )
        }
        return report
    }

    func list() throws -> ListReport { try request(["list", "--json"]) }
    func savedChats() throws -> SavedChatList { try request(["saved-chats", "--json"]) }
    func resume(_ chatID: String, requestID: UUID) throws -> CreateReport {
        try request(
            ["resume", chatID, "--request-id", requestID.uuidString.lowercased(), "--json"],
            timeout: 35
        )
    }
    func inspect(_ id: String) throws -> InspectReport { try request(["inspect", id, "--json"]) }
    func stop(_ id: String, force: Bool) throws -> StopReport {
        try request(["stop", id] + (force ? ["--force"] : []) + ["--json"])
    }
    func stopAll() throws -> StopAllReport {
        try request(["stop", "--all", "--yes", "--json"])
    }
    func rename(_ id: String, to name: String) throws -> RenameReport {
        try request(["rename", id, name, "--json"])
    }
    func resize(_ id: String, request: ResizeSessionRequest) throws -> ResizeReport {
        try self.request(
            [
                "resize", id,
                "--cols", String(request.cols),
                "--rows", String(request.rows),
            ] + (request.pin ? ["--pin"] : []) + ["--json"]
        )
    }
    func remove(_ id: String, force: Bool) throws -> RemoveReport {
        try request(["remove", id] + (force ? ["--force"] : []) + ["--json"])
    }
    func previewPrune() throws -> PruneReport {
        try request(["prune", "--dry-run", "--all", "--json"])
    }
    func pruneAll() throws -> PruneReport { try request(["prune", "--all", "--json"]) }
    func doctor() throws -> DoctorReport { try request(["doctor", "--json"]) }
    func checkForUpdate() throws -> CLIUpdateReport {
        try request(["update", "--check", "--json"], timeout: 30)
    }
    func update() throws -> CLIUpdateReport {
        try request(["update", "--json"], timeout: 120)
    }

    func create(_ request: NewSessionRequest) throws -> CreateReport {
        try self.request(
            ["create", "--manifest-file", "-", "--json"],
            stdin: encoder.encode(Self.manifest(for: request, shell: Self.loginShell()))
        )
    }

    /// The launch manifest for a new-session request.
    ///
    /// An agent is sent as its own argv with a declared identity, never as
    /// shell text: the CLI records the identity and adds the agent's
    /// conversation observer, then starts it through the login shell so it
    /// has the same PATH it would have in a terminal. A shell, with or
    /// without a custom command, is launched as before.
    static func manifest(for request: NewSessionRequest, shell: String) -> LaunchManifest {
        let size = TerminalSize(cols: request.cols, rows: request.rows)
        if let agent = request.agent.executable {
            return LaunchManifest(
                launch: .init(
                    argv: [agent],
                    cwd: request.cwd,
                    size: size,
                    agent: agent,
                    loginShell: .init(path: shell)
                ),
                display: .init(
                    name: request.name.nilIfBlank,
                    title: request.title.nilIfBlank,
                    commandLabel: nil
                )
            )
        }
        let argv = request.command.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? [shell, "-l"]
            : [shell, "-lc", request.command]
        return LaunchManifest(
            launch: .init(argv: argv, cwd: request.cwd, size: size),
            display: .init(
                name: request.name.nilIfBlank,
                title: request.title.nilIfBlank,
                commandLabel: request.command.nilIfBlank.map { _ in shell }
            )
        )
    }

    func attachmentCommand(for id: String) -> [String] {
        [executableURL.path, "attach", id]
    }

    // MARK: - Remote access

    /// Reads the remote-access lifecycle without starting anything. Safe to
    /// poll while remote access is off: it never creates the Mac identity.
    func remoteAccessStatus() throws -> RemoteAccessStatus {
        try request(["remote-access", "status", "--json"])
    }

    /// Turns remote access on. The CLI creates and stores the Mac device
    /// identity on first enable (Keychain-backed private key on macOS).
    func enableRemoteAccess() throws {
        try run(["remote-access", "enable"])
    }

    /// The global off switch: refuses new connections, cancels pending pairing
    /// material, and removes the supervised gateway credential.
    func disableRemoteAccess() throws {
        try run(["remote-access", "disable"])
    }

    func remoteDevices() throws -> [RemoteDevice] {
        try request(["remote-access", "devices", "--json"])
    }

    func grantRemoteDevice(_ deviceID: String, permission: DevicePermission) throws {
        try run(["remote-access", "grant", deviceID, permission.rawValue])
    }

    func revokeRemoteDevice(_ deviceID: String) throws {
        try run(["remote-access", "revoke", deviceID])
    }

    func remoteAudit() throws -> [RemoteAuditEvent] {
        try request(["remote-access", "audit", "--json"])
    }

    // MARK: - AI commit messages

    /// Use the selected gateway executable so Keychain sees the same code identity.
    func setCommitMessageKey(_ key: String, provider: CommitMessageProvider) throws {
        try run(["commit-message", "set-key", "--stdin", "--provider", provider.rawValue],
                stdin: Data((key + "\n").utf8))
    }

    func removeCommitMessageKey(provider: CommitMessageProvider) throws {
        try run(["commit-message", "remove-key", "--provider", provider.rawValue])
    }

    func commitMessageStatus() throws -> CommitMessageStatus {
        try request(["commit-message", "status", "--json"])
    }

    func setCommitMessageProvider(_ provider: CommitMessageProvider) throws {
        try run(["commit-message", "provider", provider.rawValue])
    }

    /// A nil model returns the provider to its default model.
    func setCommitMessageModel(_ model: String?, provider: CommitMessageProvider) throws {
        if let model {
            try run(["commit-message", "model", "--provider", provider.rawValue, "--", model])
        } else {
            try run(["commit-message", "model", "--provider", provider.rawValue, "--reset"])
        }
    }

    /// An empty order lets OpenRouter select the provider.
    func setOpenRouterRouting(order: [String], allowFallbacks: Bool) throws {
        try run(["commit-message", "routing", "--order", order.joined(separator: ","),
                 "--allow-fallbacks", allowFallbacks ? "true" : "false"])
    }

    /// Pending content-free attention events the gateway spooled.
    func remoteAttentionEvents() throws -> [RemoteAttentionEvent] {
        try request(["remote-access", "attention-events", "--json"])
    }

    func acknowledgeRemoteAttention(_ eventID: String) throws {
        try run(["remote-access", "attention-ack", eventID])
    }

    // MARK: - Attention

    func attentionMode() throws -> String? {
        struct Report: Decodable { let value: String? }
        let report: Report = try request(["config", "attention.watchdog", "--json"])
        return report.value
    }

    func attentionList() throws -> AttentionList {
        try attentionRequest(["list", "--json"])
    }

    func attentionIncident(_ id: String) throws -> AttentionIncident {
        let report: AttentionIncidentReport = try attentionRequest(["show", id, "--json"])
        return report.incident
    }

    func attentionPreferences() throws -> AttentionPreferences {
        try attentionRequest(["prefs", "get", "--json"])
    }

    func attentionDestinations() throws -> [AttentionDestinationRecord] {
        let report: AttentionDestinationsReport = try attentionRequest(["destinations", "list", "--json"])
        return report.destinations
    }

    func attentionDestination(_ id: String) throws -> AttentionDestinationReport {
        try attentionRequest(["destinations", "show", id, "--json"])
    }

    func muteAttention(session: String, muted: Bool) throws -> AttentionPreferences {
        try attentionRequest([muted ? "mute" : "unmute", session, "--json"])
    }

    func setAttentionPreferences(_ change: AttentionPreferenceChange) throws -> AttentionPreferences {
        var document: Data?
        if case .replace(let preferences) = change { document = try encoder.encode(preferences) }
        return try attentionRequest(["prefs", "set"] + change.arguments + ["--json"], stdin: document)
    }

    nonisolated func watchAttention(after cursor: String?) -> AsyncStream<String> {
        AttentionWatchProcess.lines(executableURL: executableURL, after: cursor)
    }

    /// Under `--json` a failed attention command prints an error document with
    /// a stable code on standard output.
    private func attentionRequest<Response: Decodable>(
        _ arguments: [String],
        stdin: Data? = nil
    ) throws -> Response {
        try request(["attention"] + arguments, stdin: stdin, structuredFailure: { output in
            guard let report = try? JSONDecoder().decode(AttentionErrorReport.self, from: output) else {
                return nil
            }
            return AttentionCommandError(code: report.error.code, message: report.error.message)
        })
    }

    /// Runs a command whose success is the whole result. Output is discarded so
    /// a human-readable confirmation line never has to be parsed.
    private func run(
        _ arguments: [String],
        stdin: Data? = nil,
        timeout: TimeInterval? = nil
    ) throws {
        _ = try ProcessRunner.run(
            executableURL: executableURL,
            arguments: arguments,
            stdin: stdin,
            timeout: timeout ?? self.timeout
        )
    }

    private func request<Response: Decodable>(
        _ arguments: [String],
        stdin: Data? = nil,
        timeout: TimeInterval? = nil,
        structuredFailure: ((Data) -> Error?)? = nil
    ) throws -> Response {
        let output = try ProcessRunner.run(
            executableURL: executableURL,
            arguments: arguments,
            stdin: stdin,
            timeout: timeout ?? self.timeout,
            structuredFailure: structuredFailure
        )
        do {
            return try decoder.decode(Response.self, from: output)
        } catch {
            throw LatchClientError.invalidResponse(error.localizedDescription)
        }
    }

    static func loginShell() -> String {
        guard let record = getpwuid(getuid()), let value = record.pointee.pw_shell else {
            return "/bin/zsh"
        }
        return String(cString: value)
    }
}

private enum ProcessRunner {
    static func run(
        executableURL: URL,
        arguments: [String],
        stdin: Data?,
        timeout: TimeInterval,
        structuredFailure: ((Data) -> Error?)? = nil
    ) throws -> Data {
        guard FileManager.default.isExecutableFile(atPath: executableURL.path) else {
            throw LatchClientError.executableNotFound(executableURL.path)
        }
        // The first non-flag argument is the subcommand; it is what a person
        // needs to see when a command runs out of time.
        let operation = arguments.first { !$0.hasPrefix("-") } ?? "command"

        let process = Process()
        let stdout = PipeCapture()
        let stderr = PipeCapture()
        let finished = DispatchSemaphore(value: 0)
        process.executableURL = executableURL
        process.arguments = arguments
        process.standardOutput = stdout.pipe
        process.standardError = stderr.pipe
        process.terminationHandler = { _ in finished.signal() }

        let input: Pipe?
        if stdin != nil {
            let pipe = Pipe()
            input = pipe
            process.standardInput = pipe
        } else {
            input = nil
        }
        try process.run()
        stdout.start()
        stderr.start()

        if let stdin {
            input?.fileHandleForWriting.write(stdin)
            try? input?.fileHandleForWriting.close()
        }
        if finished.wait(timeout: .now() + timeout) == .timedOut {
            process.terminate()
            var didExit = finished.wait(timeout: .now() + 2) == .success
            if !didExit {
                kill(process.processIdentifier, SIGKILL)
                didExit = finished.wait(timeout: .now() + 2) == .success
            }
            if didExit {
                _ = stdout.finish()
                _ = stderr.finish()
            } else {
                stdout.cancel()
                stderr.cancel()
            }
            throw LatchClientError.timeout(operation: operation, seconds: timeout)
        }
        let output = stdout.finish()
        let diagnostic = stderr.finish()
        guard process.terminationStatus == 0 else {
            if let failure = structuredFailure?(output) { throw failure }
            let bounded = diagnostic.suffix(8_192)
            throw LatchClientError.commandFailed(
                status: process.terminationStatus,
                diagnostic: String(decoding: bounded, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            )
        }
        return output
    }
}

/// Drains a child pipe while it runs so a response larger than the kernel pipe
/// buffer cannot deadlock the process before the timeout is observed.
private final class PipeCapture: @unchecked Sendable {
    let pipe = Pipe()

    private let group = DispatchGroup()
    private let lock = NSLock()
    private var data = Data()

    func start() {
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            let captured = pipe.fileHandleForReading.readDataToEndOfFile()
            lock.lock()
            data = captured
            lock.unlock()
            group.leave()
        }
    }

    func finish() -> Data {
        group.wait()
        lock.lock()
        defer { lock.unlock() }
        return data
    }

    func cancel() {
        try? pipe.fileHandleForReading.close()
    }
}

enum LatchClientError: LocalizedError, Equatable {
    case executableNotFound(String)
    case timeout(operation: String, seconds: TimeInterval)
    case commandFailed(status: Int32, diagnostic: String)
    case invalidResponse(String)
    case incompatibleProtocol(expected: UInt32, actual: UInt32, productVersion: String)
    case incompatibleProduct(minimum: String, actual: String)

    var errorDescription: String? {
        switch self {
        case .executableNotFound(let path):
            return "Latch CLI was not found at \(path). Choose an installed CLI in Settings or run the install command shown there."
        case .timeout(let operation, let seconds):
            // The command was cancelled from outside, so what it managed to do
            // before that is unknown; claiming otherwise would be a guess.
            let budget = max(1, Int(seconds.rounded()))
            return "`latch \(operation)` did not respond within \(budget)s and was cancelled. Retry, or run Doctor if it keeps happening."
        case .commandFailed(_, let diagnostic):
            return diagnostic.isEmpty ? "The Latch command failed." : diagnostic
        case .invalidResponse(let detail):
            return "Latch returned an incompatible response: \(detail)"
        case .incompatibleProtocol(let expected, let actual, let version):
            return "Latch \(version) uses protocol \(actual); this app requires protocol \(expected)."
        case .incompatibleProduct(let minimum, let actual):
            return "Latch CLI \(actual) is too old for this app. Install or update to \(minimum) or newer."
        }
    }
}

private extension String {
    var nilIfBlank: String? {
        let value = trimmingCharacters(in: .whitespacesAndNewlines)
        return value.isEmpty ? nil : value
    }
}
