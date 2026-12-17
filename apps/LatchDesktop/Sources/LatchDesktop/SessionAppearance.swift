import SwiftUI
import AppKit

/// Shared visual vocabulary for sessions: the state pill and the Liquid Glass
/// button and card styles. The agents'
/// logos live in AgentLogo.swift.

extension SessionState {
    var label: String { rawValue.capitalized }

    var color: Color {
        switch self {
        case .running: return .green
        case .exited: return .gray
        case .lost: return .red
        }
    }

    var symbolName: String {
        switch self {
        case .running: return "play.circle"
        case .exited: return "stop.circle"
        case .lost: return "exclamationmark.triangle"
        }
    }
}

struct StatePill: View {
    let state: SessionState

    var body: some View {
        HStack(spacing: 4) {
            Circle().frame(width: 6, height: 6)
            Text(state.label)
        }
        .font(.caption2.weight(.semibold))
        .foregroundStyle(state.color)
        .padding(.horizontal, 7)
        .padding(.vertical, 2)
        .background(state.color.opacity(0.14), in: Capsule())
    }
}

/// An icon button with its caption underneath, used for the inspector's
/// row of session actions.
struct CaptionedIconButton: View {
    let title: String
    let systemImage: String
    var role: ButtonRole?
    let action: () -> Void

    var body: some View {
        VStack(spacing: 5) {
            Button(role: role, action: action) {
                Label(title, systemImage: systemImage)
                    .labelStyle(.iconOnly)
                    .font(.system(size: 14, weight: .medium))
                    .frame(width: 22, height: 22)
            }
            .latchCircleButtonShape()
            .controlSize(.large)
            .latchGlassButtonStyle()
            .tint(role == .destructive ? .red : nil)
            .help(title)
            Text(title)
                .font(.caption)
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
        }
        .frame(maxWidth: .infinity)
    }
}

extension View {
    func latchGlassButtonStyle() -> some View {
        buttonStyle(.glass)
    }

    func latchProminentButtonStyle() -> some View {
        buttonStyle(.glassProminent)
    }

    /// A tinted toolbar button.
    func latchProminentToolbarButton() -> some View {
        buttonStyle(.glassProminent)
    }

    func latchCircleButtonShape() -> some View {
        buttonBorderShape(.circle)
    }

    /// A quiet grouped surface for content inside glass panels.
    func latchCard(cornerRadius: CGFloat = 12) -> some View {
        background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
    }
}
