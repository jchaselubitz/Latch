import Foundation

/// Whether a session has a conversation connector, as the gateway reported it.
///
/// Three states, not two. A gateway that predates the field says nothing at
/// all, which is not the same claim as a gateway saying this session has no
/// connector — the first is ignorance, the second is a fact. Routing a tap
/// treats them differently, so the decoder keeps them apart.
///
/// `commandLabel` is not a substitute and must not be used as one: it
/// describes what was launched, not whether a connector bound to it.
public enum SessionConnector: Equatable, Sendable {
    /// The gateway omitted the field, so this build cannot know.
    case unknown
    /// Explicit null: this session has no connector and never will.
    case none
    /// The named connector, `"claude"` or `"codex"` today.
    case named(String)

    public var supportsFilePreviews: Bool { self == .named("codex") }

    /// The connector's name when there is one.
    public var name: String? {
        guard case .named(let name) = self else { return nil }
        return name
    }
}

/// One row of `GET /v2/sessions`.
///
/// The session list is the CLI's `latch list --json` report, which is
/// snake_case on the wire, unlike the camelCase discovery and interaction
/// documents. The two conventions are part of the contract, so this type
/// spells its keys out rather than applying a blanket key strategy.
public struct SessionSummary: Decodable, Equatable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let title: String?
    public let state: String
    public let cwd: String
    public let commandLabel: String
    public let createdAt: String
    public let lastActivityAt: String?
    public let idleMs: Int?
    /// Nil for older gateways and rows without recorded provenance.
    public let source: SessionSource?
    public let connector: SessionConnector
    /// The agent's conversation phase as the Mac's Hub last saw it
    /// (`working`, `awaiting_input`, `idle`, ...). Nil for a shell, a stopped
    /// session, a session the Hub is not observing, or an older Mac.
    public let agentPhase: String?
    /// The session's most urgent open incident. Nil when there is none, or
    /// the Mac does not record incidents.
    public let attention: AttentionSessionSummary?

    private enum CodingKeys: String, CodingKey {
        case id
        case name
        case title
        case state
        case cwd
        case commandLabel = "command_label"
        case createdAt = "created_at"
        case lastActivityAt = "last_activity_at"
        case idleMs = "idle_ms"
        case source
        case connector
        case agentPhase = "agent_phase"
        case attention
    }

    public init(
        id: String,
        name: String,
        title: String? = nil,
        state: String,
        cwd: String,
        commandLabel: String,
        createdAt: String,
        lastActivityAt: String? = nil,
        idleMs: Int? = nil,
        connector: SessionConnector = .unknown,
        agentPhase: String? = nil,
        source: SessionSource? = nil,
        attention: AttentionSessionSummary? = nil
    ) {
        self.id = id
        self.name = name
        self.title = title
        self.state = state
        self.cwd = cwd
        self.commandLabel = commandLabel
        self.createdAt = createdAt
        self.lastActivityAt = lastActivityAt
        self.idleMs = idleMs
        self.source = source
        self.connector = connector
        self.agentPhase = agentPhase
        self.attention = attention
    }

    // Written out rather than synthesized because `connector` has three
    // states and `decodeIfPresent` can only report two: it maps both a missing
    // key and an explicit null to nil, collapsing exactly the distinction the
    // field exists to make.
    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        name = try container.decode(String.self, forKey: .name)
        title = try container.decodeIfPresent(String.self, forKey: .title)
        state = try container.decode(String.self, forKey: .state)
        cwd = try container.decode(String.self, forKey: .cwd)
        commandLabel = try container.decode(String.self, forKey: .commandLabel)
        createdAt = try container.decode(String.self, forKey: .createdAt)
        lastActivityAt = try container.decodeIfPresent(String.self, forKey: .lastActivityAt)
        idleMs = try container.decodeIfPresent(Int.self, forKey: .idleMs)
        source = try container.decodeIfPresent(SessionSource.self, forKey: .source)
        agentPhase = try container.decodeIfPresent(String.self, forKey: .agentPhase)
        // A summary this build cannot read must not cost the whole list.
        attention = try? container.decodeIfPresent(AttentionSessionSummary.self, forKey: .attention)
        if !container.contains(.connector) {
            connector = .unknown
        } else if try container.decodeNil(forKey: .connector) {
            connector = .none
        } else {
            connector = .named(try container.decode(String.self, forKey: .connector))
        }
    }

    /// What to show as the session's heading.
    public var displayName: String {
        if let title, !title.isEmpty { return title }
        return name
    }

    /// The last path component of `cwd`, which is how people recognize a
    /// session on a small screen.
    public var directoryName: String {
        URL(fileURLWithPath: cwd).lastPathComponent
    }

    /// Whether the session is still live enough to accept input.
    public var isRunning: Bool {
        state == "running" || state == "creating"
    }
}

/// `GET /v2/sessions/{id}/preview` — one read of the live pane.
///
/// This is a still, not a stream. The gateway captures the pane without
/// attaching, so obtaining one takes nothing from whoever holds the session's
/// single exclusive surface; the cost is that it stops being true the moment
/// the session repaints. A screen showing one has to say when it was taken.
///
/// Where the Mac placed one uploaded attachment. The message the phone sends
/// next names `path`, which the agent can open from any directory.
public struct AttachmentReceipt: Codable, Equatable, Sendable {
    /// Absolute path on the Mac.
    public let path: String
    /// Path relative to the session's working directory.
    public let relativePath: String
    /// The file name the Mac chose, which may differ from the one suggested.
    public let name: String
    public let bytes: Int

    public init(path: String, relativePath: String, name: String, bytes: Int) {
        self.path = path
        self.relativePath = relativePath
        self.name = name
        self.bytes = bytes
    }
}

/// Unlike the session list, the preview is a gateway document and so is
/// camelCase on the wire.
public struct SessionPreview: Decodable, Equatable, Sendable {
    /// Escape-encoded pane content, drawable by the same renderer as the live
    /// terminal stream. There is deliberately no second display path.
    public let content: String
    /// The desk's current grid. Attaching at this size is what makes the
    /// attach non-destructive: the pane does not resize, so nothing reflows.
    public let cols: Int
    public let rows: Int
    /// True while a full-screen application owns the pane, where scrollback
    /// does not exist. A client that sees this stops asking for it.
    public let alternateScreen: Bool
    public let capturedAt: String
    /// Lines of scrollback actually included, after the server's cap and the
    /// alternate screen have had their say.
    public let scrollbackLines: Int

    public init(
        content: String,
        cols: Int,
        rows: Int,
        alternateScreen: Bool,
        capturedAt: String,
        scrollbackLines: Int
    ) {
        self.content = content
        self.cols = cols
        self.rows = rows
        self.alternateScreen = alternateScreen
        self.capturedAt = capturedAt
        self.scrollbackLines = scrollbackLines
    }
}

/// `POST /v2/sessions/{id}/stop` — the `latch stop` report.
///
/// Like the session list, this is an existing CLI report reused on the wire
/// rather than a gateway document of its own, so its keys are already the
/// single words both conventions spell the same way.
public struct SessionStopReport: Decodable, Equatable, Sendable {
    /// The session the Mac resolved and stopped, which is the canonical id
    /// even when the request named the session some other way.
    public let id: String
    /// The session's state afterwards, `"exited"` for a stop that took.
    public let state: String
    /// False only when the pane outlived both signals the Mac sends. The
    /// gateway refuses that case before it reaches here, so a decoded report
    /// with `stopped == false` means a Mac that answers differently than this
    /// build expects.
    public let stopped: Bool

    public init(id: String, state: String, stopped: Bool) {
        self.id = id
        self.state = state
        self.stopped = stopped
    }
}

/// `GET /v2/sessions`.
public struct ListReport: Decodable, Equatable, Sendable {
    public let sessions: [SessionSummary]

    public init(sessions: [SessionSummary]) {
        self.sessions = sessions
    }
}

/// Everything that can go wrong between the phone and a Latch gateway.
public enum LatchError: Error, Equatable, Sendable {
    /// The gateway URL is not a usable http(s) address.
    case invalidURL(String)
    /// The token was missing or rejected.
    case unauthorized
    /// The harness declined the operation, with the reason it gave. This is
    /// the authoritative answer; the `canSend` preflight is only a hint.
    case refused(String)
    /// Any other non-2xx response.
    case http(status: Int, path: String, reason: String)
    /// The response body did not match the contract.
    case malformedResponse(String)
    /// The gateway reports a protocol major this build does not implement.
    case unsupportedProtocol(reported: Int, supported: Int)
    /// The address is the Latch control plane, which has no session API.
    case notAGateway
    /// The feature was not advertised by discovery, so it must not be used.
    case endpointUnavailable(GatewayEndpointsName)
    /// Discovery did not list this agent among the kinds the Mac launches, so
    /// it must not be asked for.
    case agentUnavailable(SessionAgent)
    /// The transport failed.
    case transport(String)
    /// A Git route refused, with its stable code and the sentence to show.
    case git(code: String, reason: String)

    /// The version disagreement behind this error, when that is what it is.
    ///
    /// Callers use this to render an actionable screen instead of a generic
    /// failure: a protocol mismatch is not a connection problem, and treating
    /// it as one costs the person a network-debugging detour.
    public var protocolMismatch: ProtocolMismatch? {
        guard case .unsupportedProtocol(let reported, let supported) = self else { return nil }
        return ProtocolMismatch(reported: reported, supported: supported)
    }

    public var message: String {
        switch self {
        case .invalidURL(let url):
            return "\(url) is not a valid gateway address."
        case .unauthorized:
            return "The Mac rejected this Remote Link credential. Re-pair the device."
        case .refused(let reason):
            return reason
        case .http(let status, let path, let reason):
            return "\(path) failed (\(status)): \(reason)"
        case .malformedResponse(let detail):
            return "The gateway sent an unexpected response: \(detail)"
        case .unsupportedProtocol(let reported, let supported):
            // Name the side that can act. The old symmetric wording ("update
            // the app or the CLI") left the person to work out which half was
            // theirs, on a screen that had already told them the computer was
            // unreachable.
            return ProtocolMismatch(reported: reported, supported: supported).summary
        case .notAGateway:
            return "This address is the Latch control plane, not the authenticated Mac gateway. Reconnect Remote Link."
        case .endpointUnavailable(let endpoint):
            return "This gateway does not offer \(endpoint.rawValue)."
        case .agentUnavailable(let agent):
            return "Your Mac's Latch does not start \(agent.displayName) sessions. Update Latch on the Mac."
        case .transport(let detail):
            return detail
        case .git(_, let reason):
            return reason
        }
    }
}
