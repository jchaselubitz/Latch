import Foundation

enum SessionState: String, Codable, CaseIterable, Sendable {
    case running
    case exited
    case lost

    var isLive: Bool { self == .running }
    var isAttachable: Bool { self != .lost }
}

struct SessionSummary: Codable, Identifiable, Hashable, Sendable {
    let id: String
    let name: String
    let title: String?
    let state: SessionState
    let cwd: String
    let commandLabel: String
    let createdAt: String
    let lastActivityAt: String?
    let idleMs: UInt64?
    var connector: String? = nil

    enum CodingKeys: String, CodingKey {
        case id, name, title, state, cwd, connector
        case commandLabel = "command_label"
        case createdAt = "created_at"
        case lastActivityAt = "last_activity_at"
        case idleMs = "idle_ms"
    }

    /// Sidebar subtitle. Titles arrive as `<id> — <description>`; the id repeats
    /// what the row already shows, so only the description survives.
    var displaySubtitle: String {
        guard let title else { return "\(commandLabel) — \(cwd)" }
        return Self.displaySubtitle(fromTitle: title)
    }

    static func displaySubtitle(fromTitle title: String) -> String {
        let trimmed = title.trimmingCharacters(in: .whitespaces)
        for separator in [" — ", " – ", " - "] {
            if let range = trimmed.range(of: separator) {
                let rest = trimmed[range.upperBound...].trimmingCharacters(in: .whitespaces)
                return rest.isEmpty ? trimmed : rest
            }
        }
        return trimmed
    }

    /// Coarse idle label matching the sidebar row (`3m idle`, `2h idle`, …).
    var displayIdleLabel: String? {
        Self.displayIdleLabel(for: idleMs)
    }

    /// Equality for UI invalidation: ignore raw timestamps that change every poll
    /// while the drawn idle text stays the same.
    func isDisplayEqual(to other: SessionSummary) -> Bool {
        id == other.id
            && name == other.name
            && title == other.title
            && state == other.state
            && cwd == other.cwd
            && commandLabel == other.commandLabel
            && connector == other.connector
            && createdAt == other.createdAt
            && displayIdleLabel == other.displayIdleLabel
    }

    static func displayIdleLabel(for milliseconds: UInt64?) -> String? {
        guard let milliseconds else { return nil }
        let seconds = milliseconds / 1_000
        if seconds < 60 { return "\(seconds)s idle" }
        let minutes = seconds / 60
        if minutes < 60 { return "\(minutes)m idle" }
        let hours = minutes / 60
        if hours < 24 { return "\(hours)h idle" }
        return "\(hours / 24)d idle"
    }

    /// Live sessions "Stop Other Sessions" would end while keeping `keptID`.
    ///
    /// Exited and lost rows are left alone; only running children are stopped.
    /// Order follows the list so confirmation and the subsequent stop calls match.
    static func otherLiveIDs(in sessions: [SessionSummary], keeping keptID: String) -> [String] {
        sessions.filter { $0.id != keptID && $0.state.isLive }.map(\.id)
    }
}

struct ListReport: Codable, Sendable {
    let sessions: [SessionSummary]
}

struct SavedChatList: Decodable, Sendable {
    let chats: [SavedChatSummary]
}

struct SavedChatSummary: Decodable, Equatable, Sendable {
    let chatId: String
    let sessionId: String
    let name: String
    let title: String?
    let createdAt: String
    let cwd: String
    let agent: String
    let canResume: Bool
    let reason: String?

    var session: SessionSummary {
        SessionSummary(
            id: sessionId, name: name, title: title, state: .exited, cwd: cwd,
            commandLabel: agent, createdAt: createdAt, lastActivityAt: nil, idleMs: nil
        )
    }
}

struct TerminalSize: Codable, Hashable, Sendable {
    let cols: UInt16
    let rows: UInt16
}

struct ExitRecord: Codable, Hashable, Sendable {
    let code: Int32?
    let signal: String?
    let exitedAt: String

    enum CodingKeys: String, CodingKey {
        case code, signal
        case exitedAt = "exited_at"
    }
}

struct InspectReport: Codable, Identifiable, Equatable, Sendable {
    let id: String
    let name: String
    let title: String?
    let state: SessionState
    let kernel: String?
    let cwd: String
    let commandLabel: String
    let createdAt: String
    let initialSize: TerminalSize
    let size: TerminalSize?
    let exit: ExitRecord?
    let attached: UInt?

    enum CodingKeys: String, CodingKey {
        case id, name, title, state, kernel, cwd, size, exit, attached
        case commandLabel = "command_label"
        case createdAt = "created_at"
        case initialSize = "initial_size"
    }
}

struct CreateReport: Codable, Sendable {
    let protocolVersion: UInt32
    let session: CreatedSession
}

struct CreatedSession: Codable, Identifiable, Sendable {
    let id: String
    let name: String
    let state: SessionState
    let createdAt: String
}

struct StopReport: Codable, Sendable {
    let id: String
    let state: SessionState
    let stopped: Bool
}
struct StopAllReport: Codable, Sendable { let sessions: [StopReport] }
struct RenameReport: Codable, Sendable { let id: String; let name: String }
struct RemoveReport: Codable, Sendable { let id: String; let removed: Bool }

struct ResizeReport: Codable, Sendable {
    let id: String
    let cols: UInt16
    let rows: UInt16
    let pinned: Bool
}

struct RetainedSession: Codable, Identifiable, Sendable {
    var id: String { sessionID }
    let sessionID: String
    let reclaimableInMs: UInt64

    enum CodingKeys: String, CodingKey {
        case sessionID = "id"
        case reclaimableInMs = "reclaimable_in_ms"
    }
}

struct PruneReport: Codable, Sendable {
    let reclaimed: [String]
    let retained: [RetainedSession]
    let dryRun: Bool

    enum CodingKeys: String, CodingKey {
        case reclaimed, retained
        case dryRun = "dry_run"
    }
}

struct CapabilitiesReport: Codable, Equatable, Sendable {
    let protocolVersion: UInt32
    let productVersion: String
    let capabilities: CapabilityFlags
}

struct CapabilityFlags: Codable, Equatable, Sendable {
    let create: Bool
    let openViewer: Bool
    let localAttach: Bool
    let cloudAttach: Bool
    let selfUpdate: Bool
    let extensions: [String]
}

struct DoctorReport: Codable, Sendable {
    /// Kernel used by the selected Latch CLI.
    let kernel: String?
    let findings: [DoctorFinding]
}
struct DoctorFinding: Codable, Identifiable, Sendable {
    var id: String { code }
    let code: String
    let severity: String
    let message: String
}

enum CLIUpdateStatus: String, Codable, Sendable {
    case current
    case available
    case installed
}

struct CLIUpdateReport: Codable, Sendable {
    let status: CLIUpdateStatus
    let currentVersion: String
    let latestVersion: String?
    let releaseURL: URL?
    let installedPath: String?

    enum CodingKeys: String, CodingKey {
        case status
        case currentVersion = "current_version"
        case latestVersion = "latest_version"
        case releaseURL = "release_url"
        case installedPath = "installed_path"
    }
}

/// What a new session starts.
enum SessionAgent: String, CaseIterable, Identifiable, Sendable {
    case shell
    case claude
    case codex

    var id: String { rawValue }

    /// Agents first, so the common choice sits under the pointer.
    static let displayOrder: [SessionAgent] = [.claude, .codex, .shell]

    var title: String {
        switch self {
        case .shell: return "Shell"
        case .claude: return "Claude Code"
        case .codex: return "Codex"
        }
    }

    /// The agent's executable name, which is also its `launch.agent`
    /// identity; `nil` for a shell.
    var executable: String? {
        switch self {
        case .shell: return nil
        case .claude: return "claude"
        case .codex: return "codex"
        }
    }

    /// The agent a listed session runs. The CLI labels a session with the
    /// basename of its program, so an agent launch reads as its executable
    /// and anything else is a shell or a custom command.
    init(commandLabel: String) {
        let program = commandLabel.split(separator: " ").first.map(String.init) ?? ""
        let name = (program as NSString).lastPathComponent.lowercased()
        self = SessionAgent.allCases.first { $0.executable == name } ?? .shell
    }
}

extension SessionSummary {
    var agent: SessionAgent { SessionAgent(commandLabel: commandLabel) }

    /// The working directory as a short chip: home becomes `~`, and anything
    /// deeper than one folder below it keeps only its last component.
    var abbreviatedDirectory: String {
        Self.abbreviatedDirectory(cwd, home: FileManager.default.homeDirectoryForCurrentUser.path)
    }

    static func abbreviatedDirectory(_ path: String, home: String) -> String {
        var display = path
        if path == home {
            return "~"
        } else if path.hasPrefix(home + "/") {
            display = "~" + path.dropFirst(home.count)
        }
        let components = display.split(separator: "/", omittingEmptySubsequences: true)
        guard components.count > 2 else { return display }
        let root = display.hasPrefix("~") ? "~" : ""
        return "\(root)/…/\(components.last!)"
    }
}

/// What the sidebar narrows the session list to.
enum SessionFilter: Hashable, Sendable {
    case all
    case state(SessionState)
    case agent(SessionAgent)

    func includes(_ session: SessionSummary) -> Bool {
        switch self {
        case .all: return true
        case .state(let state): return session.state == state
        case .agent(let agent): return session.agent == agent
        }
    }

    var title: String {
        switch self {
        case .all: return "All Sessions"
        case .state(let state): return state.rawValue.capitalized
        case .agent(let agent): return agent.title
        }
    }
}

struct NewSessionRequest: Sendable {
    var name = ""
    var title = ""
    var cwd = FileManager.default.homeDirectoryForCurrentUser.path
    var agent = SessionAgent.shell
    /// Custom shell command; used only when `agent` is `.shell`.
    var command = ""
    var cols: UInt16 = 120
    var rows: UInt16 = 36
}

struct ResizeSessionRequest: Sendable {
    var cols: UInt16
    var rows: UInt16
    var pin = false
}

struct LaunchManifest: Encodable, Sendable {
    let formatVersion = 1
    let launch: Launch
    let display: Display

    struct Launch: Encodable, Sendable {
        let argv: [String]
        let cwd: String
        let env: [String: String] = [:]
        let inheritEnv = true
        let size: TerminalSize
        let term = "xterm-256color"
        /// Declared agent identity; `argv[0]` must be that agent's executable.
        var agent: String? = nil
        /// Starts `argv` through this login shell, wrapped by the CLI after it
        /// has prepared the agent's observer.
        var loginShell: LoginShell? = nil

        enum CodingKeys: String, CodingKey {
            case argv, cwd, env, size, term, agent
            case inheritEnv = "inherit_env"
            case loginShell = "login_shell"
        }
    }

    struct LoginShell: Encodable, Sendable {
        let path: String
    }

    struct Display: Encodable, Sendable {
        let name: String?
        let title: String?
        let commandLabel: String?
        let source = Source()

        enum CodingKeys: String, CodingKey {
            case name, title, source
            case commandLabel = "command_label"
        }
    }

    struct Source: Encodable, Sendable { let kind = "desktop" }

    enum CodingKeys: String, CodingKey {
        case formatVersion = "format_version"
        case launch, display
    }
}
