import SwiftUI
import XCTest
@testable import LatchDesktop

// MARK: - Support

private let trustID = "inc_3b1f0c9d5e7a42b8a1c4d6e8f0a2b4c6"
private let trustSession = "ses_19c2a4f1b80a1f30"

/// The W1 example documents, shared with the other implementations.
private func fixture(_ name: String) throws -> Data {
    var url = URL(fileURLWithPath: #filePath)
    for _ in 0..<5 { url.deleteLastPathComponent() }
    return try Data(contentsOf: url.appendingPathComponent("fixtures/attention/v1/\(name).json"))
}

private func decode<T: Decodable>(_ type: T.Type, _ name: String) throws -> T {
    try JSONDecoder().decode(type, from: fixture(name))
}

/// One line, as `watch` prints it.
private func line(_ name: String) throws -> String {
    let object = try JSONSerialization.jsonObject(with: fixture(name))
    return String(decoding: try JSONSerialization.data(withJSONObject: object), as: UTF8.self)
}

private func incident(
    id: String = trustID,
    session: String = trustSession,
    urgency: String = "action_required",
    summary: String = "waiting_for_directory_trust",
    observation: String = "live",
    status: String = "open",
    muted: Bool = false,
    resolution: String? = nil,
    openedAt: String = "2026-12-14T12:00:02Z"
) -> AttentionIncident {
    AttentionIncident(
        incidentId: id, sessionRef: session, category: "needs_input", urgency: urgency,
        status: status, observation: observation, openedAt: openedAt,
        summaryCode: summary, suggestedAction: "open_terminal", acknowledgements: [],
        muted: muted, coverage: "full", resolution: resolution
    )
}

private func list(_ incidents: [AttentionIncident], asOf: String = "epoch:1") -> AttentionList {
    AttentionList(
        incidents: incidents, asOf: asOf, coverage: [],
        capacity: AttentionCapacity(watched: incidents.count, limit: 64, dropped: 0)
    )
}

private let noPreferences = AttentionPreferences(
    mutedCategories: [], mutedSessions: [],
    stall: .init(enabled: false, afterSeconds: 900), explicitWatches: []
)

private final class FakeCommands: AttentionCommands, @unchecked Sendable {
    var mode: String? = "on"
    var current = list([])
    var listError: Error?
    var shown: [String: AttentionIncident] = [:]
    var preferences = noPreferences
    var changes: [AttentionPreferenceChange] = []
    var mutes: [String] = []
    var watched: [String] = []
    var watchedAfter: [String?] = []

    func attentionMode() async throws -> String? { mode }
    func attentionList() async throws -> AttentionList {
        if let listError { throw listError }
        return current
    }
    func attentionIncident(_ id: String) async throws -> AttentionIncident {
        guard let found = shown[id] else {
            throw AttentionCommandError(code: "not_found", message: "no such incident")
        }
        return found
    }
    func attentionPreferences() async throws -> AttentionPreferences { preferences }
    var destinationRecords: [AttentionDestinationRecord] = []
    var destinationReports: [String: AttentionDestinationReport] = [:]
    var destinationsError: Error?
    func attentionDestinations() async throws -> [AttentionDestinationRecord] {
        if let destinationsError { throw destinationsError }
        return destinationRecords
    }
    func attentionDestination(_ id: String) async throws -> AttentionDestinationReport {
        guard let found = destinationReports[id] else {
            throw AttentionCommandError(code: "not_found", message: "no such destination")
        }
        return found
    }
    func muteAttention(session: String, muted: Bool) async throws -> AttentionPreferences {
        mutes.append("\(muted ? "mute" : "unmute") \(session)")
        preferences.mutedSessions = muted ? [session] : []
        return preferences
    }
    func setAttentionPreferences(_ change: AttentionPreferenceChange) async throws -> AttentionPreferences {
        changes.append(change)
        if case .replace(let next) = change { preferences = next }
        return preferences
    }
    func watchAttention(after cursor: String?) -> AsyncStream<String> {
        watchedAfter.append(cursor)
        let lines = watched
        return AsyncStream { continuation in
            lines.forEach { continuation.yield($0) }
            continuation.finish()
        }
    }
}

@MainActor
private final class FakeCenter: AttentionNotificationCenter {
    var authorized = true
    var posted: [AttentionNotification] = []
    var removed: [String] = []
    /// What would be on screen: identifier to body.
    var showing: [String: String] = [:]
    /// Runs while the permission request is still unanswered.
    var whileAsking: (() async -> Void)?

    func authorize() async -> Bool {
        if let whileAsking {
            self.whileAsking = nil
            await whileAsking()
        }
        return authorized
    }
    func post(_ notification: AttentionNotification) async throws {
        posted.append(notification)
        showing[notification.identifier] = notification.body
    }
    func remove(_ identifiers: [String]) {
        removed += identifiers
        identifiers.forEach { showing[$0] = nil }
    }
}

/// Notification records held in memory, so tests leave no preference files.
private final class MemoryDefaults: UserDefaults {
    private var values: [String: Any] = [:]

    override func dictionary(forKey defaultName: String) -> [String: Any]? {
        values[defaultName] as? [String: Any]
    }
    override func set(_ value: Any?, forKey defaultName: String) {
        values[defaultName] = value
    }
    override func removeObject(forKey defaultName: String) {
        values[defaultName] = nil
    }
}

private func scratchDefaults() -> UserDefaults { MemoryDefaults() }

@MainActor
private func makeStore(
    _ commands: FakeCommands,
    center: FakeCenter? = nil,
    supported: Bool = true
) -> AttentionStore {
    AttentionStore(
        notifier: AttentionNotifier(center: center ?? FakeCenter(), defaults: scratchDefaults()),
        environment: { (commands, supported) }
    )
}

// MARK: - Decoding and the store

final class AttentionDecodingTests: XCTestCase {
    func testExampleDocumentsDecode() throws {
        let document = try decode(AttentionList.self, "list")
        XCTAssertEqual(document.asOf, "5f1c9a0b7d3e4c21:41")
        XCTAssertEqual(document.incidents.first?.sessionRef, trustSession)
        XCTAssertEqual(document.incidents.first?.summaryCode, "waiting_for_directory_trust")
        XCTAssertEqual(document.coverage.map(\.reason), [nil, "screen_only", "capacity"])
        XCTAssertEqual(document.capacity.dropped, 1)

        let preferences = try decode(AttentionPreferences.self, "preferences")
        XCTAssertEqual(preferences.mutedCategories, ["rate_limited"])
        XCTAssertEqual(preferences.stall.afterSeconds, 900)

        struct History: Decodable { let incidents: [AttentionIncident] }
        let resolved = try XCTUnwrap(decode(History.self, "history").incidents.first)
        XCTAssertFalse(resolved.isOpen)
        XCTAssertEqual(resolved.resolution, "resumed")
        XCTAssertEqual(resolved.acknowledgements.first?.note, "investigating")
        XCTAssertFalse(resolved.isAlertable)
    }

    func testPreferencesEncodeAsTheContractDocument() throws {
        let preferences = try decode(AttentionPreferences.self, "preferences")
        let written = try JSONSerialization.jsonObject(with: JSONEncoder().encode(preferences)) as? NSDictionary
        let original = try JSONSerialization.jsonObject(with: fixture("preferences")) as? NSDictionary
        XCTAssertEqual(written, original)
    }

    func testWatchRecords() throws {
        XCTAssertEqual(
            AttentionWatchRecord.parse(try line("event-opened")),
            .event(incidentID: trustID, cursor: "5f1c9a0b7d3e4c21:41")
        )
        guard case .gap(let snapshot) = AttentionWatchRecord.parse(try line("snapshot-gap")) else {
            return XCTFail("expected a gap")
        }
        XCTAssertEqual(snapshot.incidents.count, 1)
        XCTAssertNil(AttentionWatchRecord.parse("{\"schema\":\"latch.attention.later/9\"}"))
        XCTAssertNil(AttentionWatchRecord.parse("not json"))
    }

    func testUnknownCodesReadAsNeedsAttention() {
        let future = incident(urgency: "someday", summary: "waiting_for_a_new_thing")
        XCTAssertEqual(AttentionText.summary(future.summaryCode), "Needs attention")
        XCTAssertFalse(future.isAlertable)
    }
}

@MainActor
final class AttentionStoreTests: XCTestCase {
    func testAGapReplacesLocalStateAndWatchingResumesFromTheCursor() async throws {
        let commands = FakeCommands()
        commands.current = list([incident(id: "inc_old")], asOf: "old:7")
        let center = FakeCenter()
        let store = makeStore(commands, center: center)
        await store.refresh()
        await store.settleNotifications()

        commands.watched = [try line("snapshot-gap")]
        await store.watchOnce()
        await store.settleNotifications()

        XCTAssertEqual(commands.watchedAfter, ["old:7"])
        XCTAssertEqual(store.incidents.map(\.incidentId), [trustID])
        XCTAssertEqual(store.cursor, "5f1c9a0b7d3e4c21:41")
        // The notification for the incident the snapshot dropped is withdrawn.
        XCTAssertEqual(Set(center.showing.keys), [trustID])
    }

    func testAnEventReadsTheListAgain() async throws {
        let commands = FakeCommands()
        let store = makeStore(commands)
        await store.refresh()
        await store.settleNotifications()
        XCTAssertTrue(store.incidents.isEmpty)

        commands.current = list([incident()], asOf: "5f1c9a0b7d3e4c21:41")
        await store.receive(try line("event-opened"))
        XCTAssertEqual(store.incidents.count, 1)
        XCTAssertEqual(store.cursor, "5f1c9a0b7d3e4c21:41")
    }

    func testOneFailedReadKeepsStateAndNotifications() async {
        let commands = FakeCommands()
        commands.current = list([incident()])
        let center = FakeCenter()
        let store = makeStore(commands, center: center)
        await store.refresh()
        await store.settleNotifications()

        commands.listError = LatchClientError.timeout(operation: "attention", seconds: 20)
        let current = await store.refresh()
        await store.settleNotifications()
        XCTAssertFalse(current)
        XCTAssertEqual(store.availability, .ready)
        XCTAssertEqual(store.incidents.count, 1)
        XCTAssertTrue(center.removed.isEmpty)

        await store.refresh()
        await store.settleNotifications()
        guard case .failed = store.availability else { return XCTFail("expected a failure") }
        XCTAssertTrue(center.removed.isEmpty, "a failed read proves nothing cleared")
    }

    func testOffAndUnsupportedStates() async {
        let commands = FakeCommands()
        commands.current = list([incident()])
        let center = FakeCenter()
        let store = makeStore(commands, center: center)
        await store.refresh()
        await store.settleNotifications()

        commands.mode = "off"
        await store.refresh()
        await store.settleNotifications()
        XCTAssertEqual(store.availability, .off)
        XCTAssertTrue(store.incidents.isEmpty)
        XCTAssertTrue(center.showing.isEmpty)

        let old = makeStore(commands, supported: false)
        await old.refresh()
        XCTAssertEqual(old.availability, .unsupported)
    }

    func testShadowModeListsWithoutNotifying() async {
        for mode in [nil, "shadow"] as [String?] {
            let commands = FakeCommands()
            commands.mode = mode
            commands.current = list([incident()])
            let center = FakeCenter()
            let store = makeStore(commands, center: center)
            await store.refresh()
            await store.settleNotifications()
            XCTAssertEqual(store.incidents.count, 1)
            XCTAssertFalse(store.alertsEnabled)
            XCTAssertTrue(center.posted.isEmpty)
        }
    }

    func testRowShowsTheMostUrgentIncidentWithItsStatus() async {
        let commands = FakeCommands()
        commands.current = list([
            incident(id: "inc_waiting", urgency: "waiting", summary: "rate_limit_waiting"),
            incident(id: "inc_trust"),
        ])
        let store = makeStore(commands)
        await store.refresh()
        await store.settleNotifications()

        let primary = store.primaryIncident(for: trustSession)
        XCTAssertEqual(primary?.incidentId, "inc_trust")
        XCTAssertEqual(store.actionableCount, 1)
        XCTAssertNil(store.primaryIncident(for: "ses_other"))

        let now = AttentionText.date("2026-12-14T12:03:10Z")!
        XCTAssertEqual(
            AttentionText.statusLine(incident(), now: now),
            "Waiting for directory trust · 3 min · Open terminal"
        )
        XCTAssertEqual(
            AttentionText.statusLine(incident(muted: true), now: now),
            "Waiting for directory trust · 3 min · Open terminal · Muted"
        )
        XCTAssertEqual(
            AttentionText.statusLine(incident(observation: "unknown"), now: now),
            "Waiting for directory trust · 3 min · Status unknown"
        )
    }

    func testCoverageAndCapacityWarnings() async throws {
        let commands = FakeCommands()
        commands.current = try decode(AttentionList.self, "list")
        let store = makeStore(commands)
        await store.refresh()
        await store.settleNotifications()
        XCTAssertEqual(
            store.warnings(knownSessions: ["ses_19c2a5d0c11a2041", "ses_19c2a60000b32152"]),
            [
                "1 session is not being watched: the limit of 64 watched sessions was reached.",
                "1 session partly watched: only the screen can be read.",
            ]
        )
    }

    func testAMissingOwnerAndRefusedIncidentsAreWarned() async throws {
        let commands = FakeCommands()
        var current = list([incident()])
        current.health = AttentionHealth(ownerRunning: false, refusedOpen: 3, openLimit: 200)
        commands.current = current
        let store = makeStore(commands)
        await store.refresh()
        await store.settleNotifications()
        XCTAssertEqual(
            store.warnings(knownSessions: [trustSession]),
            [
                "No Latch watchdog is running: these incidents are as last recorded and new blockers are not being detected.",
                "3 blockers were not recorded: the limit of 200 open incidents was reached.",
            ]
        )
        // A list from an older CLI says nothing about either.
        commands.current = list([incident()])
        await store.refresh()
        XCTAssertEqual(store.warnings(knownSessions: [trustSession]), [])
    }

    func testUnmutingARemovedSessionReplacesThePreferences() async {
        let commands = FakeCommands()
        commands.preferences.mutedSessions = ["ses_gone"]
        let store = makeStore(commands)
        await store.refresh()
        await store.settleNotifications()

        await store.setMuted("ses_gone", false, sessionExists: false)
        XCTAssertTrue(commands.mutes.isEmpty)
        XCTAssertEqual(store.preferences?.mutedSessions, [])

        await store.setMuted("ses_live", true)
        XCTAssertEqual(commands.mutes, ["mute ses_live"])
        XCTAssertTrue(store.isMuted("ses_live"))
    }

    func testPreferenceChangeArguments() {
        XCTAssertEqual(AttentionPreferenceChange.category("rate_limited", muted: true).arguments,
                       ["--mute-category", "rate_limited"])
        XCTAssertEqual(AttentionPreferenceChange.stall(enabled: false).arguments, ["--stall", "off"])
        XCTAssertEqual(AttentionPreferenceChange.stallAfter(seconds: 600).arguments, ["--stall-after", "600"])
    }
}

// MARK: - Notifications

@MainActor
final class AttentionNotifierTests: XCTestCase {
    func testOnePerIncidentWithGenericTextThenRemovedOnResolution() async {
        let center = FakeCenter()
        let notifier = AttentionNotifier(center: center, defaults: scratchDefaults())

        await notifier.reconcile([incident()], alertsEnabled: true)
        await notifier.reconcile([incident()], alertsEnabled: true)
        XCTAssertEqual(center.posted.count, 1)
        XCTAssertEqual(center.posted[0].identifier, trustID)
        XCTAssertEqual(center.posted[0].title, "Latch")
        XCTAssertEqual(center.posted[0].body, "Waiting for directory trust. Open Latch to see the session.")

        // A changed blocker replaces the notification under the same id.
        await notifier.reconcile([incident(summary: "waiting_for_permission")], alertsEnabled: true)
        XCTAssertEqual(center.posted.count, 2)
        XCTAssertEqual(Array(center.showing.keys), [trustID])

        await notifier.reconcile([], alertsEnabled: true)
        XCTAssertEqual(center.removed, [trustID])
        XCTAssertTrue(center.showing.isEmpty)
    }

    func testWhatNeverNotifies() async {
        let center = FakeCenter()
        let notifier = AttentionNotifier(center: center, defaults: scratchDefaults())
        await notifier.reconcile([
            incident(id: "inc_waiting", urgency: "waiting"),
            incident(id: "inc_muted", muted: true),
            incident(id: "inc_unknown", observation: "unknown"),
            incident(id: "inc_done", status: "resolved"),
        ], alertsEnabled: true)
        XCTAssertTrue(center.posted.isEmpty)

        await notifier.reconcile([incident(id: "inc_advisory", urgency: "advisory")], alertsEnabled: true)
        XCTAssertEqual(center.posted.map(\.identifier), ["inc_advisory"])
    }

    func testMutingWithdrawsAndUnmutingDoesNotAlertAgain() async {
        let center = FakeCenter()
        let notifier = AttentionNotifier(center: center, defaults: scratchDefaults())
        await notifier.reconcile([incident()], alertsEnabled: true)
        await notifier.reconcile([incident(muted: true)], alertsEnabled: true)
        XCTAssertTrue(center.showing.isEmpty)
        await notifier.reconcile([incident()], alertsEnabled: true)
        XCTAssertEqual(center.posted.count, 1)
    }

    func testARelaunchDoesNotAlertAgain() async {
        let defaults = scratchDefaults()
        let first = FakeCenter()
        await AttentionNotifier(center: first, defaults: defaults)
            .reconcile([incident()], alertsEnabled: true)

        let second = FakeCenter()
        let relaunched = AttentionNotifier(center: second, defaults: defaults)
        await relaunched.reconcile([incident()], alertsEnabled: true)
        XCTAssertTrue(second.posted.isEmpty)
        // And it still removes what the earlier process posted.
        await relaunched.reconcile([], alertsEnabled: true)
        XCTAssertEqual(second.removed, [trustID])
    }

    func testNothingIsRecordedUntilTheNotificationIsPosted() async {
        let defaults = scratchDefaults()
        let center = FakeCenter()
        let notifier = AttentionNotifier(center: center, defaults: defaults)
        center.whileAsking = {
            // What a relaunch would find if the app quit at this moment.
            let second = FakeCenter()
            await AttentionNotifier(center: second, defaults: defaults)
                .reconcile([incident()], alertsEnabled: true)
            XCTAssertEqual(second.posted.count, 1)
            defaults.removeObject(forKey: "attentionPostedNotifications")
            // An overlapping pass does not post a second copy.
            await notifier.reconcile([incident()], alertsEnabled: true)
        }
        await notifier.reconcile([incident()], alertsEnabled: true)
        XCTAssertEqual(center.posted.count, 1)
    }

    func testAnIncidentThatClearsWhilePermissionIsAskedIsNotPosted() async {
        let center = FakeCenter()
        let notifier = AttentionNotifier(center: center, defaults: scratchDefaults())
        center.whileAsking = { await notifier.reconcile([], alertsEnabled: true) }
        await notifier.reconcile([incident()], alertsEnabled: true)
        XCTAssertTrue(center.posted.isEmpty)
    }

    func testARefusedPermissionIsReportedAndRetried() async {
        let center = FakeCenter()
        center.authorized = false
        let notifier = AttentionNotifier(center: center, defaults: scratchDefaults())
        await notifier.reconcile([incident()], alertsEnabled: true)
        XCTAssertTrue(notifier.isBlocked)
        XCTAssertTrue(center.posted.isEmpty)

        center.authorized = true
        await notifier.reconcile([incident()], alertsEnabled: true)
        XCTAssertEqual(center.posted.count, 1)
        XCTAssertFalse(notifier.isBlocked)
    }
}

// MARK: - Navigation

/// A stand-in `latch` that answers from files, so navigation runs through the
/// real client, stores and argument lists.
@MainActor
private struct FakeLatch {
    let directory: URL
    let client: LatchClient
    let sessions: SessionStore
    let attention: AttentionStore

    init(sessions ids: [String], incidents: [AttentionIncident]) throws {
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("latch-attention-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let script = directory.appendingPathComponent("latch")
        try """
        #!/bin/sh
        here="$(dirname "$0")"
        echo "$*" >> "$here/calls"
        case "$1 $2" in
          "list --json") cat "$here/sessions.json" ;;
          "config attention.watchdog") echo '{"key":"attention.watchdog","value":"on"}' ;;
          "attention list") cat "$here/list.json" ;;
          "attention prefs") cat "$here/prefs.json" ;;
          "attention show")
            if [ -f "$here/show-$3.json" ]; then cat "$here/show-$3.json"; else
              echo '{"schema":"latch.attention.error/1","protocolVersion":1,"error":{"code":"not_found","message":"no incident"}}'
              exit 1
            fi ;;
          *) exit 1 ;;
        esac
        """.write(to: script, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)

        let rows = ids.map { id in
            "{\"id\":\"\(id)\",\"name\":\"\(id)\",\"state\":\"running\",\"cwd\":\"/tmp\",\"command_label\":\"zsh\",\"created_at\":\"2026-12-14T11:00:00Z\"}"
        }
        try "{\"sessions\":[\(rows.joined(separator: ","))]}"
            .write(to: directory.appendingPathComponent("sessions.json"), atomically: true, encoding: .utf8)
        try JSONEncoder().encode(noPreferences).write(to: directory.appendingPathComponent("prefs.json"))

        let client = LatchClient(executableURL: script)
        self.client = client
        sessions = SessionStore(client: client)
        attention = AttentionStore(
            notifier: AttentionNotifier(center: FakeCenter(), defaults: scratchDefaults()),
            environment: { (client, true) }
        )
        try setOpen(incidents)
    }

    private func json(_ incident: AttentionIncident) -> [String: Any] {
        var object: [String: Any] = [
            "incidentId": incident.incidentId, "sessionRef": incident.sessionRef,
            "category": incident.category, "urgency": incident.urgency,
            "status": incident.status, "observation": incident.observation,
            "openedAt": incident.openedAt, "summaryCode": incident.summaryCode,
            "suggestedAction": incident.suggestedAction, "acknowledgements": [Any](),
            "muted": incident.muted, "coverage": incident.coverage,
        ]
        object["resolution"] = incident.resolution
        return object
    }

    func setOpen(_ incidents: [AttentionIncident]) throws {
        let document: [String: Any] = [
            "incidents": incidents.map(json), "asOf": "epoch:1", "coverage": [Any](),
            "capacity": ["watched": 1, "limit": 64, "dropped": 0],
        ]
        try JSONSerialization.data(withJSONObject: document)
            .write(to: directory.appendingPathComponent("list.json"))
    }

    func setResolved(_ incident: AttentionIncident) throws {
        try JSONSerialization.data(withJSONObject: ["incident": json(incident)])
            .write(to: directory.appendingPathComponent("show-\(incident.incidentId).json"))
    }

    func calls() throws -> String {
        try String(contentsOf: directory.appendingPathComponent("calls"), encoding: .utf8)
    }

    func remove() {
        try? FileManager.default.removeItem(at: directory)
    }
}

@MainActor
final class AttentionNavigationTests: XCTestCase {
    private let other = "ses_19c2a5d0c11a2041"

    func testLinksAndNotificationPayloads() throws {
        XCTAssertEqual(
            AttentionTarget(url: URL(string: "latch://sessions/\(trustSession)")!),
            AttentionTarget(sessionID: trustSession)
        )
        for bad in [
            "latch://sessions/", "latch://sessions/nope", "latch://sessions/ses_a/extra",
            "latch://other/ses_a", "https://sessions/ses_a", "latch://sessions/ses_%3Brm",
        ] {
            XCTAssertNil(AttentionTarget(url: URL(string: bad)!), bad)
        }
        let notification = AttentionNotification(incident())
        XCTAssertEqual(
            AttentionTarget(userInfo: notification.userInfo),
            AttentionTarget(sessionID: trustSession, incidentID: trustID)
        )
    }

    func testAnOpenBlockerSelectsItsSessionWithoutOpeningATerminal() async throws {
        let latch = try FakeLatch(sessions: [other, trustSession], incidents: [incident()])
        defer { latch.remove() }
        latch.sessions.showsAttentionInbox = true
        latch.sessions.search = "zzz"

        await latch.sessions.navigate(
            to: AttentionTarget(sessionID: trustSession, incidentID: trustID), attention: latch.attention
        )
        XCTAssertEqual(latch.sessions.selection, [trustSession])
        XCTAssertFalse(latch.sessions.showsAttentionInbox)
        XCTAssertEqual(latch.sessions.search, "")
        XCTAssertNil(latch.sessions.attentionNotice)
        XCTAssertFalse(try latch.calls().contains("attach"))
    }

    func testAResolvedBlockerSaysItCleared() async throws {
        let latch = try FakeLatch(sessions: [trustSession], incidents: [])
        defer { latch.remove() }
        try latch.setResolved(incident(status: "resolved", resolution: "answered"))

        await latch.sessions.navigate(
            to: AttentionTarget(sessionID: trustSession, incidentID: trustID), attention: latch.attention
        )
        XCTAssertEqual(latch.sessions.selection, [trustSession])
        XCTAssertEqual(latch.sessions.attentionNotice, AttentionNotice(
            kind: .cleared, message: "“Waiting for directory trust” has cleared. It was answered."
        ))
    }

    func testAPrunedBlockerStillSaysItCleared() async throws {
        let latch = try FakeLatch(sessions: [trustSession], incidents: [])
        defer { latch.remove() }
        await latch.sessions.navigate(
            to: AttentionTarget(sessionID: trustSession, incidentID: trustID), attention: latch.attention
        )
        XCTAssertEqual(latch.sessions.attentionNotice?.message,
                       "That alert has cleared and is no longer on record.")
    }

    func testAMissingSessionSaysWhy() async throws {
        let latch = try FakeLatch(sessions: [other], incidents: [])
        defer { latch.remove() }
        await latch.sessions.navigate(
            to: AttentionTarget(sessionID: trustSession), attention: latch.attention
        )
        XCTAssertEqual(latch.sessions.attentionNotice, AttentionNotice(
            kind: .unavailable,
            message: "That session is no longer in Latch. It was removed or pruned."
        ))
        XCTAssertFalse(latch.sessions.selection.contains(trustSession))
    }

    func testAnUnreachableCLIIsNotReportedAsCleared() async throws {
        let latch = try FakeLatch(sessions: [trustSession], incidents: [])
        latch.remove()
        await latch.sessions.navigate(
            to: AttentionTarget(sessionID: trustSession, incidentID: trustID), attention: latch.attention
        )
        XCTAssertEqual(latch.sessions.attentionNotice?.kind, .unavailable)
    }

    func testAClickThatLaunchesTheAppWaitsForTheCLI() async throws {
        let latch = try FakeLatch(sessions: [trustSession], incidents: [incident()])
        defer { latch.remove() }
        var asked = 0
        let client = latch.client
        let attention = AttentionStore(
            notifier: AttentionNotifier(center: FakeCenter(), defaults: scratchDefaults()),
            environment: {
                asked += 1
                return asked > 3 ? (client, true) : nil
            }
        )
        await latch.sessions.navigate(
            to: AttentionTarget(sessionID: trustSession, incidentID: trustID), attention: attention
        )
        XCTAssertEqual(latch.sessions.selection, [trustSession])
        XCTAssertNil(latch.sessions.attentionNotice)
    }

    func testARouteBeforeTheWindowIsReadyIsDeliveredOnce() {
        let router = AttentionRouter()
        router.route(AttentionTarget(sessionID: trustSession))
        var delivered: [AttentionTarget] = []
        router.handler = { delivered.append($0) }
        router.handler = { delivered.append($0) }
        XCTAssertEqual(delivered, [AttentionTarget(sessionID: trustSession)])
    }
}

// MARK: - Click-through in the window

/// Hosts the real sessions window and follows a notification click into it.
@MainActor
final class AttentionClickThroughUITests: XCTestCase {
    func testAClickLeavesTheInboxAndSelectsTheSessionRow() async throws {
        let other = "ses_19c2a5d0c11a2041"
        let latch = try FakeLatch(sessions: [other, trustSession], incidents: [incident()])
        defer { latch.remove() }
        _ = await latch.sessions.refreshNow()
        await latch.attention.refresh()
        latch.sessions.selection = [other]
        latch.sessions.showsAttentionInbox = true

        _ = NSApplication.shared
        let view = SessionsView(
            store: latch.sessions,
            updates: UpdateController(),
            remoteAccess: RemoteAccessController(),
            attention: latch.attention,
            openSettings: {}
        )
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1200, height: 700),
            styleMask: [.titled, .resizable], backing: .buffered, defer: false
        )
        window.isReleasedWhenClosed = false
        window.contentViewController = NSHostingController(rootView: view)
        window.setContentSize(NSSize(width: 1200, height: 700))
        window.orderFrontRegardless()
        defer { window.close() }
        try await settle()

        let router = AttentionRouter()
        router.handler = { target in
            Task { await latch.sessions.navigate(to: target, attention: latch.attention) }
        }
        // What the delegate does with a clicked notification.
        let clicked = AttentionNotification(incident())
        router.route(try XCTUnwrap(AttentionTarget(userInfo: clicked.userInfo)))

        let deadline = Date().addingTimeInterval(10)
        while latch.sessions.selection != [trustSession] && Date() < deadline {
            try await settle()
        }
        XCTAssertEqual(latch.sessions.selection, [trustSession])
        XCTAssertFalse(latch.sessions.showsAttentionInbox)

        // The session list is on screen again with a row selected.
        var selected = 0
        while selected == 0 && Date() < deadline {
            try await settle()
            selected = tables(in: window.contentView)
                .filter { $0.numberOfRows >= 2 && $0.effectiveStyle != .sourceList }
                .reduce(0) { $0 + $1.numberOfSelectedRows }
        }
        XCTAssertEqual(selected, 1)
    }

    private func settle() async throws {
        try await Task.sleep(nanoseconds: 200_000_000)
    }

    private func tables(in view: NSView?) -> [NSTableView] {
        guard let view else { return [] }
        return (view as? NSTableView).map { [$0] } ?? view.subviews.flatMap { tables(in: $0) }
    }
}

// MARK: - Destinations

/// Output of the branch's `latch attention destinations … --json`, recorded
/// from a throwaway `LATCH_HOME` and never written by hand.
private func destinationData(_ name: String) throws -> Data {
    var url = URL(fileURLWithPath: #filePath)
    url.deleteLastPathComponent()
    return try Data(contentsOf: url.appendingPathComponent("Fixtures/destinations/\(name).json"))
}

private func destination(_ name: String) throws -> AttentionDestinationReport {
    try JSONDecoder().decode(AttentionDestinationReport.self, from: destinationData(name))
}

private let shownFixtures = [
    "show-local", "show-webhook-active", "show-webhook-failing", "show-webhook-paused",
    "show-webhook-revoked", "show-mcp-none", "show-mcp-active", "show-mcp-lapsed", "show-mcp-gone",
]

/// Every string a report can put on screen.
private func rendered(_ report: AttentionDestinationReport) -> [String] {
    let summary = AttentionDestinationSummary(report)
    var lines = [summary.title, summary.state, summary.lastDelivery, report.destination.destinationId]
    lines += summary.failure
    lines += summary.subscription.map { [$0] } ?? []
    lines += summary.stages.flatMap { [$0.title, $0.detail] }
    lines += AttentionDestinationText.host(of: report.endpoint).map { [$0] } ?? []
    return lines
}

final class AttentionDestinationsTests: XCTestCase {
    func testListDecodes() throws {
        let report = try JSONDecoder().decode(
            AttentionDestinationsReport.self, from: destinationData("list"))
        XCTAssertEqual(report.destinations.count, 9)
        XCTAssertEqual(
            Set(report.destinations.map(\.kind)), ["local_stream", "webhook", "mcp_events"])
        XCTAssertEqual(
            Set(report.destinations.map(\.state)), ["active", "paused", "revoked", "failing"])
    }

    func testEachKindAndStateDecodes() throws {
        let local = try destination("show-local")
        XCTAssertEqual(local.destination.kind, "local_stream")
        XCTAssertEqual(local.destination.state, "active")
        XCTAssertNil(local.stages)
        XCTAssertTrue(AttentionDestinationSummary(local).stages.isEmpty)

        let active = try destination("show-webhook-active")
        XCTAssertEqual(active.destination.state, "active")
        XCTAssertEqual(active.stages?.transportAcceptedEvent, "evt_w18_accepted")
        XCTAssertEqual(active.destination.lastDelivery?.outcome, "accepted")

        let failing = try destination("show-webhook-failing")
        XCTAssertEqual(failing.destination.state, "failing")
        XCTAssertEqual(failing.destination.failureCount, 4)
        XCTAssertEqual(failing.destination.lastDelivery?.failure, "timeout")
        XCTAssertNotNil(failing.nextAttemptAt)

        XCTAssertEqual(try destination("show-webhook-paused").destination.state, "paused")
        XCTAssertEqual(try destination("show-webhook-revoked").destination.state, "revoked")

        XCTAssertNil(try destination("show-mcp-none").subscription)
        let subscribed = try destination("show-mcp-active")
        XCTAssertEqual(subscribed.subscription?.status, "active")
        XCTAssertEqual(subscribed.subscription?.callbackHost, "connectors.api.openai.com")
        XCTAssertEqual(try destination("show-mcp-lapsed").subscription?.status, "lapsed")
        XCTAssertEqual(try destination("show-mcp-gone").subscription?.status, "gone")
    }

    func testSubscriptionStatusLines() throws {
        let line = { try AttentionDestinationSummary(destination($0)).subscription ?? "" }
        XCTAssertTrue(try line("show-mcp-none").hasPrefix("Subscription: none"))
        XCTAssertTrue(try line("show-mcp-active").hasPrefix("Subscription: active (connectors.api.openai.com), renew before"))
        XCTAssertTrue(try line("show-mcp-lapsed").hasPrefix("Subscription: lapsed"))
        XCTAssertTrue(try line("show-mcp-gone").hasPrefix("Subscription: gone"))
        XCTAssertNil(try AttentionDestinationSummary(destination("show-webhook-active")).subscription)
    }

    func testFailingDestinationShowsCountClassAndNextAttempt() throws {
        let lines = AttentionDestinationSummary(try destination("show-webhook-failing")).failure
        XCTAssertEqual(lines.first, "4 failed deliveries in a row")
        XCTAssertTrue(lines.contains("The receiver did not answer in time"))
        XCTAssertTrue(lines.contains { $0.hasPrefix("Next attempt ") }, "\(lines)")
        XCTAssertTrue(AttentionDestinationSummary(try destination("show-webhook-active")).failure.isEmpty)
    }

    func testStagesAreFourRowsAndOnlyTheFirstShowsAResult() throws {
        let rows = AttentionDestinationSummary(try destination("show-webhook-active")).stages
        XCTAssertEqual(rows.map(\.title), [
            "Accepted by transport", "Shown in the intended chat",
            "A turn started without a prompt", "You were notified",
        ])
        guard case .accepted(_, let event) = rows[0].status else { return XCTFail("\(rows[0])") }
        XCTAssertEqual(event, "evt_w18_accepted")
        XCTAssertTrue(rows[0].detail.hasPrefix("Accepted "))
        let none = AttentionDestinationSummary(try destination("show-mcp-none")).stages
        XCTAssertEqual(none[0].status, .notYetAccepted)
    }

    func testAnUnobservableStageNeverRendersAsPassed() throws {
        for name in shownFixtures {
            for report in [try destination(name), try hostile(name)] {
                for stage in AttentionDestinationSummary(report).stages.dropFirst() {
                    XCTAssertEqual(stage.status, .notObservable, "\(name) \(stage.title)")
                    XCTAssertEqual(stage.detail, "not observable by Latch")
                    for word in ["accepted", "passed", "confirmed", "ok", "delivered"] {
                        XCTAssertFalse(stage.detail.lowercased().contains(word), "\(name) \(stage.detail)")
                    }
                }
            }
        }
        // A report that claims nothing about the stages still cannot pass them.
        let bare = AttentionDestinationReport(
            destination: try destination("show-webhook-active").destination,
            stages: AttentionDeliveryStages(notObservable: [], guide: "x"))
        XCTAssertEqual(AttentionDestinationSummary(bare).stages.dropFirst().map(\.status),
                       [.notObservable, .notObservable, .notObservable])
    }

    /// The recorded fixtures plus every field a secret could ride in.
    private func hostile(_ name: String) throws -> AttentionDestinationReport {
        var object = try JSONSerialization.jsonObject(with: destinationData(name)) as! [String: Any]
        object["secret"] = "whsec_TOPSECRET"
        object["token"] = "lmcp_TOPSECRET"
        object["responseBody"] = "{\"error\":\"body-TOPSECRET\"}"
        object["endpoint"] = "https://user:pass@hooks.example.com/path/TOPSECRET?token=TOPSECRET#frag"
        if var subscription = object["subscription"] as? [String: Any] {
            subscription["callbackUrl"] = "https://x.example/cb?token=TOPSECRET"
            subscription["secret"] = "whsec_TOPSECRET"
            object["subscription"] = subscription
        }
        let data = try JSONSerialization.data(withJSONObject: object)
        return try JSONDecoder().decode(AttentionDestinationReport.self, from: data)
    }

    func testNoSecretShapedValueReachesARenderedString() throws {
        let markers = ["whsec_", "lmcp_", "TOPSECRET", "QUERYSECRET", "token=", "?", "#", "user:pass", "/path", "hooks/abc"]
        for name in shownFixtures {
            for report in [try destination(name), try hostile(name)] {
                for text in rendered(report) {
                    for marker in markers {
                        XCTAssertFalse(text.contains(marker), "\(name): \(marker) in \(text)")
                    }
                }
            }
        }
        XCTAssertEqual(
            AttentionDestinationText.host(of: try hostile("show-webhook-active").endpoint),
            "https://hooks.example.com")
    }

    func testShadowModeNotice() throws {
        let webhook = try destination("show-webhook-active").destination
        let local = try destination("show-local").destination
        for mode in [nil, "", "shadow", " Shadow "] {
            let notice = AttentionDestinationText.modeNotice(
                mode: AttentionDestinationText.normalizedMode(mode), destinations: [webhook])
            XCTAssertNotNil(notice, "\(String(describing: mode))")
            XCTAssertTrue(notice?.contains("shadow mode") == true)
            XCTAssertTrue(notice?.contains("send nothing") == true)
        }
        XCTAssertNil(AttentionDestinationText.modeNotice(mode: "on", destinations: [webhook]))
        XCTAssertNil(AttentionDestinationText.modeNotice(mode: "shadow", destinations: [local]))
        XCTAssertNil(AttentionDestinationText.modeNotice(mode: "shadow", destinations: []))
    }

    @MainActor
    func testStoreReadsDestinationsAndSaysShadowWhenModeIsUnset() async throws {
        let commands = FakeCommands()
        commands.mode = nil
        let names = ["show-webhook-active", "show-mcp-active"]
        let reports = try names.map { try destination($0) }
        commands.destinationRecords = reports.map(\.destination)
        for report in reports { commands.destinationReports[report.destination.destinationId] = report }
        let store = makeStore(commands)
        await store.refresh()
        await store.refreshDestinations()
        XCTAssertEqual(store.destinations, reports)
        XCTAssertEqual(store.watchdogMode, "shadow")
        XCTAssertTrue(store.destinationsNotice?.contains("shadow mode") == true)

        commands.mode = "on"
        await store.refresh()
        XCTAssertNil(store.destinationsNotice)
    }

    @MainActor
    func testStoreKeepsTheLastListWhenAReadFails() async throws {
        let commands = FakeCommands()
        let report = try destination("show-webhook-active")
        commands.destinationRecords = [report.destination]
        commands.destinationReports[report.destination.destinationId] = report
        let store = makeStore(commands)
        await store.refresh()
        await store.refreshDestinations()
        commands.destinationsError = AttentionCommandError(code: "unavailable", message: "no gateway")
        await store.refreshDestinations()
        XCTAssertEqual(store.destinations, [report])
        XCTAssertEqual(store.destinationsError, "no gateway")
    }

    @MainActor
    func testEmptyStateNamesTheCreatingCommand() async throws {
        let commands = FakeCommands()
        let store = makeStore(commands)
        await store.refresh()
        await store.refreshDestinations()
        XCTAssertTrue(store.destinations.isEmpty)
        XCTAssertTrue(AttentionDestinationText.createCommand.hasPrefix("latch attention destinations add --kind "))
    }
}
