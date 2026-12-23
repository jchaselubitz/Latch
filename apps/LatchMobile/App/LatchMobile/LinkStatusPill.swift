import LatchMobileKit
import SwiftUI

/// An outlined pill: a colored dot for the link state and, when the link is
/// live, the name of the Mac on the other end of it.
struct LinkStatusPill: View {
    let status: SessionListLinkStatus
    let deviceName: String?

    var body: some View {
        OutlinedPill(text: status.pillText(deviceName: deviceName), dot: color)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(accessibilityLabel)
            .accessibilityIdentifier("sessions.linkStatus")
    }

    private var accessibilityLabel: String {
        var parts = [status.label]
        if status == .connected, let deviceName, !deviceName.isEmpty { parts.append("to \(deviceName)") }
        if let detail = status.accessibilityDetail { parts.append(detail) }
        return parts.joined(separator: ". ")
    }

    private var color: Color {
        switch status {
        case .connected: .green
        case .reconnecting: .orange
        case .macUnavailable: .secondary
        }
    }
}

/// Chooses which paired Mac the app is on. Its label is what the caller shows
/// there anyway: the link pill over a list, or the Mac's name without one.
struct MacSwitcher<Label: View>: View {
    @Environment(AppModel.self) private var model
    @Environment(PairingModel.self) private var pairing
    @ViewBuilder let label: Label

    var body: some View {
        Menu {
            Picker("Mac", selection: selection) {
                ForEach(pairing.records, id: \.mac.publicKey) { record in
                    Text(record.revoked ? "\(record.mac.displayName) (unpaired)" : record.mac.displayName)
                        .tag(record.mac.publicKey)
                }
            }
            .pickerStyle(.inline)
        } label: {
            HStack(spacing: 4) {
                label
                Image(systemName: "chevron.up.chevron.down")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityHint("Switches to another paired Mac")
        .accessibilityIdentifier("sessions.macSwitcher")
    }

    private var selection: Binding<String> {
        Binding(
            get: { pairing.record?.mac.publicKey ?? "" },
            set: { model.use($0, from: pairing) }
        )
    }
}
