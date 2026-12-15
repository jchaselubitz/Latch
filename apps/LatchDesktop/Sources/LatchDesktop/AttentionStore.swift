import Foundation

/// Desktop's copy of the open incidents, read through `latch attention`.
///
/// `list` is the source of what is shown. `watch` only says that something
/// changed (and, after a gap, hands over a replacement snapshot), so the store
/// never rebuilds an incident from events.
@MainActor
final class AttentionStore: ObservableObject {
    enum Availability: Equatable {
        case loading
        /// The selected CLI has no `latch attention`.
        case unsupported
        /// `attention.watchdog = "off"`.
        case off
        case ready
        case failed(String)
    }

    @Published private(set) var availability: Availability = .loading
    @Published private(set) var incidents: [AttentionIncident] = []
    @Published private(set) var coverage: [AttentionSessionCoverage] = []
    @Published private(set) var capacity: AttentionCapacity?
    @Published private(set) var health: AttentionHealth?
    @Published private(set) var preferences: AttentionPreferences?
    /// Incidents are recorded in every mode but `off`; only `on` notifies.
    @Published private(set) var alertsEnabled = false
    @Published private(set) var notificationsBlocked = false
    @Published var actionError: String?
    /// `attention.watchdog` as configured; an unset mode is `shadow`.
    @Published private(set) var watchdogMode = "shadow"
    @Published private(set) var destinations: [AttentionDestinationReport] = []
    /// Why the destinations could not be read, when they could not.
    @Published private(set) var destinationsError: String?

    private(set) var cursor: String?

    private let notifier: AttentionNotifier
    private let environment: () -> (commands: AttentionCommands, supported: Bool)?
    private var refreshInFlight = false
    private var refreshRequested = false
    private var consecutiveFailures = 0
    private var watcher: Task<Void, Never>?
    private var notifying: Task<Void, Never>?

    /// `environment` answers with the commands of the selected CLI, or `nil`
    /// while its capabilities are not yet known.
    init(
        notifier: AttentionNotifier,
        environment: @escaping () -> (commands: AttentionCommands, supported: Bool)?
    ) {
        self.notifier = notifier
        self.environment = environment
    }

    // MARK: - Reading

    /// The incident a session row shows: the most urgent, then the oldest.
    func primaryIncident(for sessionID: String) -> AttentionIncident? {
        sortedIncidents.first { $0.sessionRef == sessionID }
    }

    var sortedIncidents: [AttentionIncident] {
        incidents.sorted {
            let left = Self.rank($0.urgency), right = Self.rank($1.urgency)
            return left != right ? left < right : $0.openedAt < $1.openedAt
        }
    }

    /// Incidents someone should act on, for the sidebar badge.
    var actionableCount: Int { incidents.filter(\.isAlertable).count }

    private static func rank(_ urgency: String) -> Int {
        switch urgency {
        case "action_required": return 0
        case "advisory": return 1
        default: return 2
        }
    }

    func isMuted(_ sessionID: String) -> Bool {
        preferences?.mutedSessions.contains(sessionID) == true
    }

    /// Capacity and coverage warnings, grouped by reason.
    func warnings(knownSessions: Set<String>) -> [String] {
        var lines: [String] = []
        if health?.ownerRunning == false {
            lines.append("No Latch watchdog is running: these incidents are as last recorded and new blockers are not being detected.")
        }
        if let health, health.refusedOpen > 0 {
            let noun = health.refusedOpen == 1 ? "blocker was" : "blockers were"
            lines.append("\(health.refusedOpen) \(noun) not recorded: the limit of \(health.openLimit) open incidents was reached.")
        }
        if let capacity, capacity.dropped > 0 {
            let noun = capacity.dropped == 1 ? "session is" : "sessions are"
            lines.append("\(capacity.dropped) \(noun) not being watched: the limit of \(capacity.limit) watched sessions was reached.")
        }
        let limited = coverage.filter {
            $0.coverage != "full" && knownSessions.contains($0.sessionRef) && $0.reason != "capacity"
        }
        let groups = Dictionary(grouping: limited) { "\($0.coverage)|\($0.reason ?? "")" }
        for key in groups.keys.sorted() {
            guard let group = groups[key], let first = group.first else { continue }
            let noun = group.count == 1 ? "session" : "sessions"
            let level = first.coverage == "unavailable" ? "not watched" : "partly watched"
            lines.append("\(group.count) \(noun) \(level): \(AttentionText.coverageReason(first.reason)).")
        }
        return lines
    }

    /// Reads the current state. Returns whether it is current.
    @discardableResult
    func refresh() async -> Bool {
        if refreshInFlight {
            refreshRequested = true
            while refreshInFlight { try? await Task.sleep(nanoseconds: 20_000_000) }
            return availability == .ready && consecutiveFailures == 0
        }
        refreshInFlight = true
        defer { refreshInFlight = false }
        var current = false
        repeat {
            refreshRequested = false
            current = await load()
        } while refreshRequested
        return current
    }

    private func load() async -> Bool {
        guard let (commands, supported) = environment() else { return false }
        guard supported else {
            become(.unsupported)
            return false
        }
        do {
            let mode = try await commands.attentionMode()?
                .trimmingCharacters(in: .whitespaces).lowercased()
            if mode == "off" {
                become(.off)
                return false
            }
            let list = try await commands.attentionList()
            let preferences = try await commands.attentionPreferences()
            if self.preferences != preferences { self.preferences = preferences }
            if alertsEnabled != (mode == "on") { alertsEnabled = mode == "on" }
            let normalized = AttentionDestinationText.normalizedMode(mode)
            if watchdogMode != normalized { watchdogMode = normalized }
            consecutiveFailures = 0
            if availability != .ready { availability = .ready }
            apply(list)
            return true
        } catch let error as AttentionCommandError where error.code == "watchdog_off" {
            become(.off)
            return false
        } catch {
            consecutiveFailures += 1
            // One slow answer keeps the last good state on screen.
            if consecutiveFailures >= 2 || availability == .loading {
                let failed = Availability.failed(error.localizedDescription)
                if availability != failed { availability = failed }
            }
            return false
        }
    }

    private func become(_ next: Availability) {
        if availability != next { availability = next }
        if !incidents.isEmpty { incidents = [] }
        if !coverage.isEmpty { coverage = [] }
        capacity = nil
        health = nil
        if !destinations.isEmpty { destinations = [] }
        cursor = nil
        notifier.removeAll()
    }

    private func apply(_ list: AttentionList) {
        if incidents != list.incidents { incidents = list.incidents }
        if coverage != list.coverage { coverage = list.coverage }
        if capacity != list.capacity { capacity = list.capacity }
        if health != list.health { health = list.health }
        cursor = list.asOf
        notify(list.incidents)
    }

    /// Not awaited: a pass can sit on the macOS permission prompt, and this
    /// read is part of the session poll.
    private func notify(_ incidents: [AttentionIncident]) {
        let enabled = alertsEnabled
        notifying = Task {
            await notifier.reconcile(incidents, alertsEnabled: enabled)
            if notificationsBlocked != notifier.isBlocked { notificationsBlocked = notifier.isBlocked }
        }
    }

    /// Waits for the latest notification pass.
    func settleNotifications() async {
        await notifying?.value
    }

    /// A click can launch the app, before the CLI has reported what it can do.
    func waitForCLI(timeout: TimeInterval = 15) async {
        let deadline = Date().addingTimeInterval(timeout)
        while environment() == nil && Date() < deadline {
            try? await Task.sleep(nanoseconds: 100_000_000)
        }
    }

    /// One incident by id, open or resolved; `nil` when no longer on record.
    func incident(_ id: String) async throws -> AttentionIncident? {
        if let open = incidents.first(where: { $0.incidentId == id }) { return open }
        guard let (commands, supported) = environment(), supported else { return nil }
        do {
            return try await commands.attentionIncident(id)
        } catch let error as AttentionCommandError where error.code == "not_found" {
            return nil
        }
    }

    // MARK: - Destinations

    /// Reads every destination and its detail through the command line. A
    /// failure keeps the last list and says why; it never blanks the page.
    func refreshDestinations() async {
        guard availability == .ready, let (commands, supported) = environment(), supported else { return }
        do {
            let records = try await commands.attentionDestinations()
            var reports: [AttentionDestinationReport] = []
            for record in records {
                do {
                    reports.append(try await commands.attentionDestination(record.destinationId))
                } catch let error as AttentionCommandError where error.code == "not_found" {
                    continue // revoked and removed between the two reads
                }
            }
            if destinations != reports { destinations = reports }
            if destinationsError != nil { destinationsError = nil }
        } catch {
            destinationsError = error.localizedDescription
        }
    }

    /// The notice that pushes are not being sent, or `nil`.
    var destinationsNotice: String? {
        AttentionDestinationText.modeNotice(mode: watchdogMode, destinations: destinations.map(\.destination))
    }

    // MARK: - Watching

    func startWatching() {
        guard watcher == nil else { return }
        watcher = Task { [weak self] in
            while !Task.isCancelled {
                let started = Date()
                let watched = await self?.watchOnce() ?? false
                // A watch that ends at once is failing; do not spin on it.
                let pause: UInt64 = watched && Date().timeIntervalSince(started) < 5 ? 10 : 1
                try? await Task.sleep(nanoseconds: pause * 1_000_000_000)
            }
        }
    }

    func stopWatching() {
        watcher?.cancel()
        watcher = nil
    }

    /// Follows one `watch` process until it ends or the CLI changes.
    /// Returns `false` when there was nothing to watch yet.
    @discardableResult
    func watchOnce() async -> Bool {
        guard availability == .ready,
              let (commands, supported) = environment(), supported else { return false }
        for await line in commands.watchAttention(after: cursor) {
            guard !Task.isCancelled else { break }
            await receive(line)
        }
        return true
    }

    func receive(_ line: String) async {
        switch AttentionWatchRecord.parse(line) {
        case .event(_, let next):
            await refresh()
            // The list may already be past this event; never move backwards
            // within one store epoch.
            if Self.isLater(next, than: cursor) { cursor = next }
        case .gap(let snapshot):
            apply(snapshot)
        case .failure:
            cursor = nil
        case nil:
            break
        }
    }

    private static func isLater(_ next: String, than current: String?) -> Bool {
        guard let current else { return true }
        let left = next.split(separator: ":"), right = current.split(separator: ":")
        guard left.count == 2, right.count == 2, left[0] == right[0],
              let a = UInt64(left[1]), let b = UInt64(right[1]) else { return false }
        return a > b
    }

    // MARK: - Settings

    func setMuted(_ sessionID: String, _ muted: Bool, sessionExists: Bool = true) async {
        await change { commands in
            if !muted && !sessionExists, var next = self.preferences {
                next.mutedSessions.removeAll { $0 == sessionID }
                return try await commands.setAttentionPreferences(.replace(next))
            }
            return try await commands.muteAttention(session: sessionID, muted: muted)
        }
    }

    func setPreference(_ change: AttentionPreferenceChange) async {
        await self.change { try await $0.setAttentionPreferences(change) }
    }

    private func change(_ operation: (AttentionCommands) async throws -> AttentionPreferences) async {
        guard let (commands, supported) = environment(), supported else { return }
        do {
            preferences = try await operation(commands)
            actionError = nil
        } catch {
            actionError = error.localizedDescription
        }
        await refresh()
    }
}
