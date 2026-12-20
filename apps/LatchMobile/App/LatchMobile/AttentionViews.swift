import LatchMobileKit
import SwiftUI

/// What needs the person, across every session on the linked Mac.
///
/// A row says why, for how long and what to do, and opens its session through
/// the same fresh check a tapped alert makes. There is no approval control
/// here: a prompt is answered on the session's own screen.
struct AttentionInboxView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            // Durations are read to the minute.
            TimelineView(.periodic(from: .now, by: 30)) { timeline in
                content(now: timeline.date)
            }
            .navigationTitle("Attention")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .task { await model.refreshAttention() }
        }
    }

    @ViewBuilder
    private func content(now: Date) -> some View {
        List {
            Section {
                ForEach(model.attentionIncidents, id: \.incidentId) { incident in
                    row(incident, now: now)
                }
            } footer: {
                footer
            }
        }
        .overlay {
            if model.attentionIncidents.isEmpty {
                if model.attentionLoaded {
                    ContentUnavailableView(
                        "Nothing needs you",
                        systemImage: "checkmark.circle",
                        description: Text(model.attentionStale
                            ? "As of before the connection dropped."
                            : "Sessions that stop for you are listed here.")
                    )
                } else if let error = model.attentionError {
                    ContentUnavailableView(
                        "Couldn’t read the inbox",
                        systemImage: "exclamationmark.triangle",
                        description: Text(error)
                    )
                } else {
                    ProgressView()
                }
            }
        }
        .safeAreaInset(edge: .top, spacing: 0) { warningBanner }
        .refreshable { await model.refreshAttention() }
    }

    /// Above the list and its empty state, so no watchdog never reads as
    /// all-clear. Absent when there is nothing to warn about.
    @ViewBuilder
    private var warningBanner: some View {
        let lines = model.attentionWarnings
        if !lines.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(lines, id: \.self) { line in
                    Label(line, systemImage: "exclamationmark.triangle.fill")
                        .font(.footnote)
                        .foregroundStyle(.orange)
                        .accessibilityLabel("Warning: \(line)")
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
            .background(.bar)
        }
    }

    @ViewBuilder
    private var footer: some View {
        VStack(alignment: .leading, spacing: 4) {
            if model.attentionStale, !model.attentionIncidents.isEmpty {
                Text("From before the connection dropped.")
            }
            if model.attentionUnwatchedCount > 0 {
                Text(model.attentionUnwatchedCount == 1
                    ? "1 session is not being watched: your Mac reached its limit."
                    : "\(model.attentionUnwatchedCount) sessions are not being watched: your Mac reached its limit.")
            }
            if let error = model.attentionError, model.attentionLoaded {
                Text(error)
            }
        }
    }

    private func row(_ incident: AttentionIncident, now: Date) -> some View {
        let session = model.sessions.first { $0.id == incident.sessionRef }
        return Button {
            open(incident)
        } label: {
            VStack(alignment: .leading, spacing: 3) {
                Text(session?.headline.primary ?? "Session not listed")
                    .font(.body)
                    .foregroundStyle(.primary)
                    .lineLimit(2)
                Text(incident.statusLine(permission: model.attentionPermission, now: now))
                    .font(.footnote)
                    .foregroundStyle(incident.urgency == .actionRequired ? Color.orange : Color.secondary)
                if let status = incident.statusText {
                    Text(status)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityHint("Opens the session")
        .swipeActions(edge: .trailing) { controls(for: incident) }
        .contextMenu { controls(for: incident) }
    }

    /// Acknowledge and mute, only for a grant that may use them. A watch-only
    /// phone gets neither.
    @ViewBuilder
    private func controls(for incident: AttentionIncident) -> some View {
        if model.canAcknowledgeAttention,
           !incident.acknowledgements.contains(where: { $0.actorKind == .person }) {
            Button {
                Task { await model.acknowledge(incident) }
            } label: {
                Label("Acknowledge", systemImage: "eye")
            }
            .tint(.blue)
        }
        if model.canManageAttention {
            AttentionMuteButton(sessionID: incident.sessionRef)
        }
    }

    private func open(_ incident: AttentionIncident) {
        dismiss()
        Task { await model.openAttention(sessionID: incident.sessionRef, incidentID: incident.incidentId) }
    }
}

/// Stops or restores one session's alerts. The caller has checked the grant.
struct AttentionMuteButton: View {
    let sessionID: String
    @Environment(AppModel.self) private var model

    var body: some View {
        let muted = model.isAttentionMuted(sessionID: sessionID)
        Button {
            Task { await model.setAttentionMuted(!muted, sessionID: sessionID) }
        } label: {
            Label(muted ? "Unmute alerts" : "Mute alerts", systemImage: muted ? "bell" : "bell.slash")
        }
    }
}

/// Which alerts the Mac sends. Shown only to a phone with control, which is
/// what the routes behind it require.
struct AttentionSettingsSection: View {
    @Environment(AppModel.self) private var model
    @State private var changingCompletionAlerts = false

    var body: some View {
        if model.canManageAttention, let preferences = model.attentionPreferences {
            Section {
                if let enabled = preferences.completionAlertsEnabled {
                    Toggle("Agent completions", isOn: Binding(
                        get: { enabled },
                        set: { enabled in
                            changingCompletionAlerts = true
                            Task {
                                defer { changingCompletionAlerts = false }
                                await model.setCompletionAlertsEnabled(enabled)
                            }
                        }
                    ))
                    .disabled(changingCompletionAlerts || !model.linkState.isUsable)
                }
                ForEach(AttentionText.switchableCategories, id: \.self) { category in
                    Toggle(AttentionText.category(category), isOn: Binding(
                        get: { !preferences.mutedCategories.contains(category) },
                        set: { notifies in
                            Task { await model.setAttentionNotifies(notifies, category: category) }
                        }
                    ))
                }
                ForEach(preferences.mutedSessions, id: \.self) { sessionID in
                    LabeledContent(
                        model.sessions.first { $0.id == sessionID }?.headline.primary ?? sessionID
                    ) {
                        Button("Unmute") {
                            Task { await model.setAttentionMuted(false, sessionID: sessionID) }
                        }
                    }
                }
            } header: {
                Text("Attention alerts")
            } footer: {
                Text("These apply to every device. Muted items stay in the inbox; only their alerts stop.")
                if let error = model.attentionError {
                    Text(error)
                }
            }
            .task { await model.refreshAttentionPreferences() }
        }
    }
}

/// In a chat: the session is stopped on something only its terminal shows.
/// The card only leads there; nothing is answered from it.
struct AttentionChatCardView: View {
    let card: AttentionChatCard
    let openTerminal: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label {
                Text(card.title).font(.subheadline.weight(.semibold))
            } icon: {
                Image(systemName: "exclamationmark.bubble").foregroundStyle(.orange)
            }
            if let note = card.note {
                Text(note).font(.footnote).foregroundStyle(.secondary)
            }
            switch card.action {
            case .takeTerminal(let enabled):
                button(AttentionChatCard.takeTerminalTitle, enabled: enabled)
                    .accessibilityHint(AttentionChatCard.takeTerminalWarning)
                Text(AttentionChatCard.takeTerminalWarning)
                    .font(.footnote).foregroundStyle(.secondary)
            case .viewTerminal(let enabled):
                button(AttentionChatCard.viewTerminalTitle, enabled: enabled)
            case .useMac:
                Text(AttentionChatCard.useMacText)
                    .font(.footnote).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(14)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .padding(.horizontal, 16)
        .padding(.bottom, 8)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("conversation.attention")
    }

    private func button(_ title: String, enabled: Bool) -> some View {
        Button(title, systemImage: "terminal", action: openTerminal)
            .buttonStyle(.borderedProminent)
            .disabled(!enabled)
            .accessibilityIdentifier("conversation.attention.terminal")
    }
}

/// A short note over the screen an alert opened: that it cleared, could not
/// be checked, or is waiting for the Mac.
struct AttentionNoticeBanner: View {
    let notice: AttentionNotice
    let dismiss: () -> Void

    var body: some View {
        Button(action: dismiss) {
            HStack(spacing: 10) {
                Image(systemName: symbol)
                    .foregroundStyle(notice.kind == .cleared ? Color.green : Color.secondary)
                VStack(alignment: .leading, spacing: 2) {
                    Text(notice.title).font(.subheadline.weight(.semibold))
                    Text(notice.message).font(.footnote).foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 16)
        .accessibilityElement(children: .combine)
        .accessibilityHint("Dismisses this note")
        .accessibilityIdentifier("attention.notice")
    }

    private var symbol: String {
        switch notice.kind {
        case .cleared: "checkmark.circle.fill"
        case .waitingForMac: "laptopcomputer"
        default: "questionmark.circle"
        }
    }
}
