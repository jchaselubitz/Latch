import Foundation

// `latch attention destinations list|show --json`.
//
// The delivery stages are not in the canonical destination schema; they are in
// the command-line report, so this is decoded from that output. Codes stay
// strings, so a value from a newer CLI reads generically instead of failing.
// Only the fields below are ever rendered: an endpoint is reduced to its host,
// and a response body, a token or a secret has no field to land in.

struct AttentionDestinationRecord: Decodable, Equatable, Identifiable, Sendable {
    struct LastDelivery: Decodable, Equatable, Sendable {
        let eventId: String
        let at: String
        let outcome: String
        var stage: String?
        var failure: String?
    }

    let destinationId: String
    let kind: String
    let state: String
    var lastDelivery: LastDelivery?
    let failureCount: Int

    var id: String { destinationId }
}

struct AttentionDestinationsReport: Decodable, Sendable {
    let destinations: [AttentionDestinationRecord]
}

struct AttentionSubscription: Decodable, Equatable, Sendable {
    let id: String
    /// `active`, `lapsed`, `gone` or `unsubscribed`.
    let status: String
    var callbackHost: String?
    let refreshedAt: String
    let refreshBefore: String
    var endedAt: String?
}

struct AttentionDeliveryStages: Decodable, Equatable, Sendable {
    var transportAcceptedAt: String?
    var transportAcceptedEvent: String?
    let notObservable: [String]
    let guide: String
}

/// `latch attention destinations show --json`.
struct AttentionDestinationReport: Decodable, Equatable, Sendable {
    let destination: AttentionDestinationRecord
    var endpoint: String? = nil
    var localTesting: Bool? = nil
    var nextAttemptAt: String? = nil
    var subscription: AttentionSubscription? = nil
    var stages: AttentionDeliveryStages? = nil
}

// MARK: - What is shown

enum AttentionDestinationText {
    /// Where the three stages Latch cannot see are explained.
    static let guidePath = "docs/ASSISTANT_DELIVERY.md"
    static let guideSection = "Checking the stages Latch cannot see"
    static let notObservable = "not observable by Latch"

    static func kindTitle(_ kind: String) -> String {
        switch kind {
        case "webhook": return "Webhook"
        case "mcp_events": return "MCP events"
        case "local_stream": return "Local stream"
        case "apns_device": return "Phone"
        case "desktop": return "Desktop"
        default: return "Destination"
        }
    }

    static func stateTitle(_ state: String) -> String {
        switch state {
        case "active": return "Active"
        case "paused": return "Paused"
        case "revoked": return "Revoked"
        case "failing": return "Failing"
        default: return "Unknown"
        }
    }

    /// A destination that pushes to a receiver Latch cannot see into.
    static func hasStages(_ kind: String) -> Bool { kind == "webhook" || kind == "mcp_events" }

    static func failureClass(_ code: String?) -> String {
        switch code {
        case "timeout": return "The receiver did not answer in time"
        case "connection_failed": return "Could not connect to the receiver"
        case "rejected": return "The receiver rejected the delivery"
        case "unauthorized": return "The receiver refused the credentials"
        case "rate_limited": return "The receiver is rate limiting"
        case "payload_too_large": return "The receiver says the payload is too large"
        default: return "The delivery failed"
        }
    }

    /// `nil` or an unset mode is `shadow`.
    static func normalizedMode(_ raw: String?) -> String {
        let mode = raw?.trimmingCharacters(in: .whitespaces).lowercased() ?? ""
        return mode.isEmpty ? "shadow" : mode
    }

    /// Shown when pushes cannot be sent, so an idle destination is not read as
    /// broken. `nil` when the watchdog is on or nothing here pushes.
    static func modeNotice(mode: String, destinations: [AttentionDestinationRecord]) -> String? {
        guard mode != "on", destinations.contains(where: { hasStages($0.kind) }) else { return nil }
        return "The watchdog is in \(mode) mode, so webhooks and MCP events send nothing. "
            + "A destination with no deliveries is not broken. "
            + "Run `latch config attention.watchdog on` to start sending."
    }

    /// The host of an endpoint, never its path, query, user information or
    /// fragment, which is where a secret would be.
    static func host(of endpoint: String?) -> String? {
        guard let endpoint, let components = URLComponents(string: endpoint),
              let host = components.host, !host.isEmpty else { return nil }
        let scheme = components.scheme.map { "\($0)://" } ?? ""
        let port = components.port.map { ":\($0)" } ?? ""
        return scheme + host + port
    }

    static func time(_ timestamp: String?) -> String? {
        guard let timestamp, let date = AttentionText.date(timestamp) else { return nil }
        return date.formatted(date: .abbreviated, time: .shortened)
    }

    /// The command that creates a destination, for the empty state.
    static let createCommand = "latch attention destinations add --kind webhook --observe --all-sessions --url https://…"
    static let createHelp = "Add one with `\(createCommand)`. Desktop only shows destinations; it does not create or change them."

}

/// One of the four delivery stages, as the detail shows it.
struct AttentionStageRow: Equatable, Identifiable, Sendable {
    enum Status: Equatable, Sendable {
        /// The receiver answered 2xx: the one stage Latch can confirm.
        case accepted(at: String, event: String?)
        /// Latch has not seen a delivery accepted.
        case notYetAccepted
        /// Only the receiver can say. There is no passed form of this.
        case notObservable
    }

    let title: String
    let status: Status

    var id: String { title }

    /// What the row says. An unobservable stage never reads as a result.
    var detail: String {
        switch status {
        case .accepted(let at, let event):
            let when = AttentionDestinationText.time(at) ?? at
            return event.map { "Accepted \(when) · \($0)" } ?? "Accepted \(when)"
        case .notYetAccepted:
            return "No delivery accepted yet"
        case .notObservable:
            return AttentionDestinationText.notObservable
        }
    }

    /// The four stages, in order. Only the first can ever show a result.
    static func rows(for stages: AttentionDeliveryStages) -> [AttentionStageRow] {
        let first: Status = stages.transportAcceptedAt.map {
            .accepted(at: $0, event: stages.transportAcceptedEvent)
        } ?? .notYetAccepted
        return [
            AttentionStageRow(title: "Accepted by transport", status: first),
            AttentionStageRow(title: "Shown in the intended chat", status: .notObservable),
            AttentionStageRow(title: "A turn started without a prompt", status: .notObservable),
            AttentionStageRow(title: "You were notified", status: .notObservable),
        ]
    }
}

/// What a destination's row and detail say, as lines of text.
struct AttentionDestinationSummary: Equatable, Sendable {
    let title: String
    let state: String
    let lastDelivery: String
    let failure: [String]
    let subscription: String?
    let stages: [AttentionStageRow]

    init(_ report: AttentionDestinationReport) {
        let destination = report.destination
        title = AttentionDestinationText.kindTitle(destination.kind)
        state = AttentionDestinationText.stateTitle(destination.state)
        lastDelivery = Self.lastDelivery(destination)
        failure = Self.failureLines(report)
        subscription = destination.kind == "mcp_events" ? Self.subscriptionLine(report.subscription) : nil
        stages = AttentionDestinationText.hasStages(destination.kind)
            ? AttentionStageRow.rows(for: report.stages ?? AttentionDeliveryStages(
                notObservable: [], guide: AttentionDestinationText.guidePath))
            : []
    }

    static func lastDelivery(_ destination: AttentionDestinationRecord) -> String {
        guard let last = destination.lastDelivery else { return "No delivery yet" }
        let when = AttentionDestinationText.time(last.at) ?? last.at
        return last.outcome == "accepted" ? "Last delivery \(when)" : "Last attempt failed \(when)"
    }

    static func failureLines(_ report: AttentionDestinationReport) -> [String] {
        let destination = report.destination
        guard destination.state == "failing" || destination.failureCount > 0 else { return [] }
        var lines = [
            destination.failureCount == 1
                ? "1 failed delivery in a row"
                : "\(destination.failureCount) failed deliveries in a row",
        ]
        if destination.lastDelivery?.outcome == "failed" {
            lines.append(AttentionDestinationText.failureClass(destination.lastDelivery?.failure))
        }
        if let next = AttentionDestinationText.time(report.nextAttemptAt) {
            lines.append("Next attempt \(next)")
        }
        return lines
    }

    static func subscriptionLine(_ subscription: AttentionSubscription?) -> String {
        guard let subscription else {
            return "Subscription: none. The assistant has not subscribed to attention events."
        }
        let deadline = AttentionDestinationText.time(subscription.refreshBefore) ?? subscription.refreshBefore
        switch subscription.status {
        case "active":
            let host = subscription.callbackHost.map { " (\($0))" } ?? ""
            return "Subscription: active\(host), renew before \(deadline)"
        case "lapsed":
            return "Subscription: lapsed. It was not renewed before \(deadline), so nothing is sent."
        case "gone":
            return "Subscription: gone. The assistant dropped it, so nothing is sent."
        default:
            return "Subscription: none. The assistant unsubscribed."
        }
    }
}
