import SwiftUI

/// A session row's status line. It keeps its own clock so the duration moves
/// between refreshes.
struct AttentionStatusLine: View {
    let incident: AttentionIncident

    var body: some View {
        TimelineView(.periodic(from: .now, by: 15)) { context in
            let line = AttentionText.statusLine(incident, now: context.date)
            Label(line, systemImage: incident.muted ? "bell.slash" : AttentionStyle.symbol(incident))
                .font(.caption)
                .foregroundStyle(AttentionStyle.tint(incident))
                .lineLimit(1)
                .truncationMode(.tail)
                .help(line)
        }
    }
}

enum AttentionStyle {
    static func symbol(_ incident: AttentionIncident) -> String {
        if incident.isUnconfirmed { return "questionmark.circle" }
        switch incident.urgency {
        case "action_required": return "exclamationmark.circle.fill"
        case "advisory": return "clock.badge.questionmark"
        default: return "hourglass"
        }
    }

    static func tint(_ incident: AttentionIncident) -> Color {
        if incident.muted || incident.isUnconfirmed || !incident.isAlertable { return .secondary }
        return incident.urgency == "action_required" ? .orange : .blue
    }
}

/// The notice left by a notification or link that could not simply show the
/// blocker it was about.
struct AttentionNoticeBanner: View {
    let notice: AttentionNotice
    let dismiss: () -> Void

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: notice.kind == .cleared ? "checkmark.circle" : "exclamationmark.triangle")
                .foregroundStyle(notice.kind == .cleared ? Color.green : Color.orange)
            Text(notice.message)
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 8)
            Button("Dismiss", action: dismiss)
                .buttonStyle(.borderless)
        }
        .padding(10)
        .background(.quaternary.opacity(0.6))
        .accessibilityElement(children: .contain)
    }
}

/// Every open incident across sessions.
struct AttentionInboxView: View {
    @ObservedObject var store: SessionStore
    @ObservedObject var attention: AttentionStore
    let openSettings: () -> Void

    var body: some View {
        List {
            if attention.availability == .ready {
                if !attention.alertsEnabled {
                    note("Alerts are off. Incidents are recorded and listed here, but nothing notifies you.", "bell.slash")
                } else if attention.notificationsBlocked {
                    note("macOS is not allowing Latch to post notifications. Allow them in System Settings › Notifications.", "bell.slash")
                }
                ForEach(attention.warnings(knownSessions: Set(store.sessions.map(\.id))), id: \.self) {
                    note($0, "eye.slash")
                }
            }
            ForEach(attention.sortedIncidents) { incident in
                row(incident)
            }
        }
        .listStyle(.inset)
        .overlay { emptyState }
        .navigationTitle("Attention")
        .navigationSubtitle(subtitle)
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Button(action: openSettings) { Label("Settings", systemImage: "gearshape") }
                    .help("Settings")
            }
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await attention.refresh() } } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                .help("Refresh")
            }
        }
        .task { await attention.refresh() }
    }

    private var subtitle: String {
        let count = attention.incidents.count
        if count == 0 { return "Nothing open" }
        return count == 1 ? "1 open" : "\(count) open"
    }

    @ViewBuilder private var emptyState: some View {
        switch attention.availability {
        case .loading:
            ProgressView()
        case .unsupported:
            EmptyStateView(
                title: "Update the Latch CLI",
                systemImage: "arrow.down.circle",
                message: "The selected CLI cannot report which sessions need attention."
            )
        case .off:
            EmptyStateView(
                title: "Watching Is Off",
                systemImage: "eye.slash",
                message: "attention.watchdog is set to off, so no incidents are recorded."
            )
        case .failed(let message):
            EmptyStateView(title: "Attention Unavailable", systemImage: "exclamationmark.triangle", message: message)
        case .ready:
            if attention.incidents.isEmpty {
                EmptyStateView(
                    title: "Nothing Needs You",
                    systemImage: "checkmark.circle",
                    message: "Sessions that stop and wait for you appear here."
                )
            }
        }
    }

    private func note(_ text: String, _ symbol: String) -> some View {
        Label(text, systemImage: symbol)
            .font(.caption)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
    }

    private func row(_ incident: AttentionIncident) -> some View {
        let session = store.sessions.first { $0.id == incident.sessionRef }
        return VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Text(session?.name ?? incident.sessionRef)
                    .fontWeight(.semibold)
                    .lineLimit(1)
                if incident.muted {
                    Image(systemName: "bell.slash")
                        .foregroundStyle(.secondary)
                        .help("Muted: no notifications. The incident stays open.")
                }
                Spacer(minLength: 8)
                if session != nil {
                    Button("Show Session") { store.reveal(incident.sessionRef) }
                    if let session, store.canOpen(session.state), !store.isSavedOnly(session.id) {
                        Button("Open Terminal") { Task { await store.open(session.id) } }
                    }
                }
            }
            AttentionStatusLine(incident: incident)
            ForEach(details(incident, session: session), id: \.self) { line in
                Text(line)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 4)
        .contextMenu {
            AttentionMuteButton(
                attention: attention,
                sessionID: incident.sessionRef,
                sessionExists: session != nil
            )
        }
    }

    private func details(_ incident: AttentionIncident, session: SessionSummary?) -> [String] {
        var lines: [String] = []
        if session == nil { lines.append("The session is no longer in the session list.") }
        if incident.isUnconfirmed {
            lines.append("Latch cannot see this session right now, so it may have changed.")
        }
        if let retry = incident.retryAt.flatMap(AttentionText.date) {
            lines.append("Retry expected at \(retry.formatted(date: .omitted, time: .shortened)).")
        }
        lines += incident.acknowledgements.map(AttentionText.acknowledgement)
        if incident.coverage != "full" { lines.append("Limited coverage for this session.") }
        return lines
    }
}

struct AttentionMuteButton: View {
    @ObservedObject var attention: AttentionStore
    let sessionID: String
    var sessionExists = true

    var body: some View {
        let muted = attention.isMuted(sessionID)
        Button(muted ? "Unmute Notifications" : "Mute Notifications") {
            Task { await attention.setMuted(sessionID, !muted, sessionExists: sessionExists) }
        }
        .disabled(attention.availability != .ready)
    }
}

struct AttentionSettingsView: View {
    @ObservedObject var store: SessionStore
    @ObservedObject var attention: AttentionStore

    var body: some View {
        Form {
            Section {
                SettingsFootnote(statusText)
                if let error = attention.actionError {
                    Text(error).font(.caption).foregroundStyle(.red)
                }
            } header: {
                SettingsSectionHeader("Alerts")
            }

            if let preferences = attention.preferences {
                Section {
                    ForEach(AttentionText.categories, id: \.self) { category in
                        Toggle(AttentionText.categoryTitle(category), isOn: Binding(
                            get: { !preferences.mutedCategories.contains(category) },
                            set: { on in
                                Task { await attention.setPreference(.category(category, muted: !on)) }
                            }
                        ))
                    }
                } header: {
                    SettingsSectionHeader("Notify Me About")
                } footer: {
                    SettingsFootnote("A category that is off stays listed in the inbox. It applies to every device.")
                }

                Section {
                    Toggle("Tell me when a working agent may have stalled", isOn: Binding(
                        get: { preferences.stall.enabled },
                        set: { on in Task { await attention.setPreference(.stall(enabled: on)) } }
                    ))
                    Stepper(
                        "After \(preferences.stall.afterSeconds / 60) minutes without progress",
                        value: Binding(
                            get: { max(1, preferences.stall.afterSeconds / 60) },
                            set: { minutes in
                                Task { await attention.setPreference(.stallAfter(seconds: minutes * 60)) }
                            }
                        ),
                        in: 1...240
                    )
                    .disabled(!preferences.stall.enabled)
                } header: {
                    SettingsSectionHeader("Possibly Stalled")
                } footer: {
                    SettingsFootnote("An advisory, off by default. Silence alone never means an agent has failed.")
                }

                Section {
                    if preferences.mutedSessions.isEmpty {
                        SettingsFootnote("No session is muted. Mute one from its context menu.")
                    }
                    ForEach(preferences.mutedSessions, id: \.self) { id in
                        let session = store.sessions.first { $0.id == id }
                        LabeledContent(session?.name ?? id) {
                            Button("Unmute") {
                                Task { await attention.setMuted(id, false, sessionExists: session != nil) }
                            }
                        }
                    }
                } header: {
                    SettingsSectionHeader("Muted Sessions")
                }
            }

            if attention.availability == .ready {
                AttentionDestinationsSection(attention: attention)
            }

            Section {
                DisclosureGroup("Connect ChatGPT Dot") {
                    VStack(alignment: .leading, spacing: 8) {
                        SettingsFootnote("Connect a persistent Dot to receive attention events through OpenAI Secure MCP Tunnel. You need a ChatGPT plan with dots, an OpenAI Platform organization, a tunnel associated with your organization and ChatGPT workspace, and an API key with Tunnels: Read and Use.")
                        SettingsFootnote("1. In Terminal, turn on the watchdog and create a read-only destination. The destination ID and bearer token are shown only once; save them securely.")
                        Text("latch config attention.watchdog on\nlatch attention destinations add --kind mcp --observe --all-sessions\nlatch config attention.mcp_http_port 4620")
                            .font(.caption.monospaced())
                            .textSelection(.enabled)
                        SettingsFootnote("2. Restart the gateway owner, then install and run OpenAI tunnel-client against http://127.0.0.1:4620/mcp. Configure the tunnel and authentication as described in the setup guide.")
                        SettingsFootnote("3. In ChatGPT, add a custom MCP server using your tunnel, install it as a plugin, and ask your dot to subscribe to the Latch plugin’s attention.event and notify you when a session needs attention.")
                        SettingsFootnote("4. Check the subscription with `latch attention destinations show dst_…` and send a synthetic event with `latch attention destinations test dst_…`.")
                        SettingsFootnote("The production Dot adapter has not yet been verified live. If bearer authentication cannot be forwarded, the guide describes an optional tokenless mode that lets any local user access the destination’s granted metadata.")
                        Link("Open complete setup and troubleshooting guide", destination: URL(string: "https://github.com/jchaselubitz/Latch/blob/main/docs/ASSISTANT_DELIVERY.md")!)
                    }
                    .padding(.top, 4)
                }
            } header: {
                SettingsSectionHeader("Persistent Agents")
            }

        }
        .formStyle(.grouped)
        .task {
            await attention.refresh()
            await attention.refreshDestinations()
        }
    }

    private var statusText: String {
        switch attention.availability {
        case .loading:
            return "Reading attention settings…"
        case .unsupported:
            return "The selected CLI cannot report which sessions need attention. Update the Latch CLI."
        case .off:
            return "attention.watchdog is set to off. Nothing is watched or recorded."
        case .failed(let message):
            return message
        case .ready:
            if !attention.alertsEnabled {
                return "Alerts are off: incidents are recorded but nothing notifies you. "
                    + "Run `latch config attention.watchdog on` to turn alerts on, for this Mac and paired phones."
            }
            if attention.notificationsBlocked {
                return "Alerts are on, but macOS is not allowing Latch to post notifications. "
                    + "Allow them in System Settings › Notifications."
            }
            return "Alerts are on."
        }
    }
}

// MARK: - Destinations

/// Where attention events are delivered, and how far each delivery got.
/// Read-only: nothing here creates, pauses, tests or revokes a destination.
struct AttentionDestinationsSection: View {
    @ObservedObject var attention: AttentionStore

    var body: some View {
        Section {
            if let notice = attention.destinationsNotice {
                Label(notice, systemImage: "moon.zzz")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let error = attention.destinationsError {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            if attention.destinations.isEmpty && attention.destinationsError == nil {
                VStack(alignment: .leading, spacing: 4) {
                    Text("No destinations").font(.callout)
                    SettingsFootnote("Add one with:")
                    Text(AttentionDestinationText.createCommand)
                        .font(.caption.monospaced())
                        .textSelection(.enabled)
                    SettingsFootnote("Desktop only shows destinations; it does not create or change them.")
                }
            }
            ForEach(attention.destinations, id: \.destination.destinationId) { report in
                AttentionDestinationRow(report: report)
            }
        } header: {
            HStack {
                SettingsSectionHeader("Destinations")
                Spacer()
                Button { Task { await attention.refreshDestinations() } } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                .buttonStyle(.borderless)
                .help("Refresh destinations")
            }
        }
    }
}

struct AttentionDestinationRow: View {
    let report: AttentionDestinationReport

    var body: some View {
        let summary = AttentionDestinationSummary(report)
        DisclosureGroup {
            VStack(alignment: .leading, spacing: 6) {
                Text(report.destination.destinationId)
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                if let host = AttentionDestinationText.host(of: report.endpoint) {
                    Text("Sends to \(host)").font(.caption).foregroundStyle(.secondary)
                }
                ForEach(summary.failure, id: \.self) { line in
                    Label(line, systemImage: "exclamationmark.triangle")
                        .font(.caption)
                        .foregroundStyle(.red)
                }
                if let subscription = summary.subscription {
                    Text(subscription).font(.caption)
                }
                if !summary.stages.isEmpty {
                    ForEach(summary.stages) { stage in
                        LabeledContent(stage.title) {
                            Text(stage.detail)
                                .font(.caption)
                                .foregroundStyle(stage.status == .notObservable ? .secondary : .primary)
                        }
                    }
                    SettingsFootnote(
                        "Latch can confirm only that the receiver accepted the delivery. See "
                            + "\(AttentionDestinationText.guidePath), “\(AttentionDestinationText.guideSection)”, "
                            + "to check the rest by hand."
                    )
                }
            }
            .padding(.vertical, 4)
        } label: {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(summary.title)
                    Text(summary.lastDelivery).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Text(summary.state)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Self.tint(report.destination.state))
            }
            .accessibilityElement(children: .combine)
        }
    }

    static func tint(_ state: String) -> Color {
        switch state {
        case "active": return .green
        case "failing": return .red
        default: return .secondary
        }
    }
}
