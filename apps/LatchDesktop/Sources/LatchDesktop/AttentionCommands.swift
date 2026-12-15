import AppKit
import Foundation

/// The `latch attention` commands Desktop uses. Desktop never reads the
/// store under `~/.latch` itself.
protocol AttentionCommands: Sendable {
    /// `attention.watchdog` as configured; `nil` when unset (shadow).
    func attentionMode() async throws -> String?
    func attentionList() async throws -> AttentionList
    func attentionIncident(_ id: String) async throws -> AttentionIncident
    func attentionPreferences() async throws -> AttentionPreferences
    /// `destinations list --json`. Read-only: Desktop creates and changes none.
    func attentionDestinations() async throws -> [AttentionDestinationRecord]
    /// `destinations show <id> --json`.
    func attentionDestination(_ id: String) async throws -> AttentionDestinationReport
    func muteAttention(session: String, muted: Bool) async throws -> AttentionPreferences
    func setAttentionPreferences(_ change: AttentionPreferenceChange) async throws -> AttentionPreferences
    /// The lines of `latch attention watch --json`, until the process ends.
    nonisolated func watchAttention(after cursor: String?) -> AsyncStream<String>
}

enum AttentionPreferenceChange: Equatable, Sendable {
    case category(String, muted: Bool)
    case stall(enabled: Bool)
    case stallAfter(seconds: Int)
    /// Replaces every preference, for a muted session that no longer exists.
    case replace(AttentionPreferences)

    var arguments: [String] {
        switch self {
        case .category(let code, let muted):
            return [muted ? "--mute-category" : "--unmute-category", code]
        case .stall(let enabled):
            return ["--stall", enabled ? "on" : "off"]
        case .stallAfter(let seconds):
            return ["--stall-after", String(seconds)]
        case .replace:
            return ["--file", "-"]
        }
    }
}

/// One `watch` child process. It is ended when the stream is dropped, and
/// `--timeout` bounds how long it can outlive an app that was killed.
final class AttentionWatchProcess: @unchecked Sendable {
    static let timeoutSeconds = 300

    static func lines(executableURL: URL, after cursor: String?) -> AsyncStream<String> {
        AsyncStream { continuation in
            let process = Process()
            let stdout = Pipe()
            process.executableURL = executableURL
            var arguments = ["attention", "watch", "--json", "--timeout", String(timeoutSeconds)]
            if let cursor { arguments += ["--after", cursor] }
            process.arguments = arguments
            process.standardOutput = stdout
            process.standardError = FileHandle.nullDevice
            do {
                try process.run()
            } catch {
                continuation.finish()
                return
            }
            let reader = HelperLineReader(handle: stdout.fileHandleForReading)
            let pump = Task {
                for await line in reader.lines {
                    continuation.yield(line)
                }
                continuation.finish()
            }
            let quit = NotificationCenter.default.addObserver(
                forName: NSApplication.willTerminateNotification, object: nil, queue: nil
            ) { _ in
                if process.isRunning { process.terminate() }
            }
            continuation.onTermination = { _ in
                NotificationCenter.default.removeObserver(quit)
                pump.cancel()
                reader.stop()
                if process.isRunning { process.terminate() }
            }
        }
    }
}
