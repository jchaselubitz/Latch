import LatchMobileKit
import SwiftUI

/// Connection trouble, or content this build could not place, pinned above
/// the transcript.
struct ConversationConnectionBanner: View {
    let error: String?
    let skippedUpdates: Int

    var body: some View {
        if let error {
            banner(systemImage: "antenna.radiowaves.left.and.right", text: error)
        } else if skippedUpdates > 0 {
            // Placeholder rows already show unrecognized items in place;
            // content that could not be placed at all is only visible here.
            banner(
                systemImage: "arrow.down.app.dashed",
                text: "Some updates need a newer version of Latch (\(skippedUpdates) skipped)."
            )
            .foregroundStyle(.secondary)
        }
    }

    private func banner(systemImage: String, text: String) -> some View {
        HStack(spacing: 6) {
            Image(systemName: systemImage)
            Text(text).lineLimit(2)
            Spacer(minLength: 0)
        }
        .font(.caption2)
        .padding(.horizontal, 14)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.thinMaterial)
    }
}

/// Sends that did not simply succeed. A refused send and an uncertain one
/// look different and offer different ways out: a refused message was not
/// delivered, so its text goes back to the composer; an uncertain one may
/// have arrived, so sending it again is labelled as a new message. Every way
/// out that sends creates a new operation; nothing is replayed on its own.
struct ConversationOperationRows: View {
    let operations: [ConversationOperationPresentation]
    let actions: ConversationScreenActions

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(operations) { operation in
                ConversationOperationRow(operation: operation, actions: actions)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.thinMaterial)
    }
}

/// Messages waiting for the agent to be ready. Each can be sent into the
/// running turn, pulled back into the composer, or deleted; the rest go out by
/// themselves, oldest first.
struct ConversationQueuedRows: View {
    let messages: [ConversationQueuedMessage]
    let steerableTurnID: String?
    let actions: ConversationScreenActions

    /// More rows than this scroll, so a long queue leaves room to read.
    private static let unscrolledRows = 2
    private static let scrollHeight: CGFloat = 210

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label(messages.count == 1 ? "1 queued message" : "\(messages.count) queued messages", systemImage: "clock")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .accessibilityAddTraits(.isHeader)
            if messages.count > Self.unscrolledRows {
                ScrollView { rows }
                    .frame(height: Self.scrollHeight)
            } else {
                rows
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .accessibilityIdentifier("conversation.queued")
    }

    private var rows: some View {
        VStack(spacing: 6) {
            ForEach(messages) { message in
                row(message)
            }
        }
    }

    private func row(_ message: ConversationQueuedMessage) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(message.text)
                .font(.callout)
                .lineLimit(2)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let failure = message.failure {
                Text(failure)
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("conversation.queued.failure")
            }
            HStack(spacing: 8) {
                if let steerableTurnID {
                    Button { actions.steerQueued(message.id, steerableTurnID) } label: {
                        Label("Steer", systemImage: "arrow.turn.down.right")
                    }
                    .tint(.accentColor)
                    .accessibilityHint("Sends this message into the current turn.")
                    .accessibilityIdentifier("conversation.queued.steer")
                }
                Button { actions.editQueued(message.id) } label: {
                    Label("Edit", systemImage: "pencil")
                }
                .accessibilityHint("Moves this message back into the composer.")
                .accessibilityIdentifier("conversation.queued.edit")
                Button(role: .destructive) { actions.removeQueued(message.id) } label: {
                    Label("Delete", systemImage: "trash")
                }
                .accessibilityHint("Removes this message without sending it.")
                .accessibilityIdentifier("conversation.queued.remove")
            }
            .buttonStyle(.bordered)
            .disabled(!message.canChange)
        }
        .controlSize(.small)
        .padding(10)
        .background(Color.secondary.opacity(0.1), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("conversation.queued.message")
    }
}

struct ConversationOperationRow: View {
    let operation: ConversationOperationPresentation
    let actions: ConversationScreenActions

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            VStack(alignment: .leading, spacing: 2) {
                Label(operation.title, systemImage: symbol)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(tint)
                Text(operation.detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Text(operation.text)
                    .font(.callout)
                    .lineLimit(2)
                    .textSelection(.enabled)
            }
            .accessibilityElement(children: .combine)
            HStack(spacing: 8) {
                ForEach(operation.actions, id: \.self) { action in
                    button(for: action)
                }
                Spacer(minLength: 0)
            }
            .controlSize(.small)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(tint.opacity(0.1), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .accessibilityIdentifier("conversation.operation.\(kindName)")
    }

    @ViewBuilder
    private func button(for action: ConversationOperationPresentation.Action) -> some View {
        let label = operation.label(for: action)
        switch action {
        case .edit:
            Button(label) { actions.edit(operation.id) }
                .buttonStyle(.borderedProminent)
                .accessibilityIdentifier("conversation.operation.edit")
        case .sendAgain:
            Button(label) { actions.retry(operation.id) }
                .buttonStyle(.bordered)
                .accessibilityIdentifier("conversation.operation.sendAgain")
        case .dismiss:
            Button(label) { actions.dismiss(operation.id) }
                .buttonStyle(.borderless)
                .accessibilityIdentifier("conversation.operation.dismiss")
        }
    }

    private var symbol: String {
        switch operation.kind {
        case .refused: "arrow.uturn.backward.circle"
        case .uncertain: "questionmark.circle"
        case .needsReview: "exclamationmark.circle"
        }
    }

    private var tint: Color {
        switch operation.kind {
        case .refused: .orange
        case .uncertain: .indigo
        case .needsReview: .secondary
        }
    }

    private var kindName: String {
        switch operation.kind {
        case .refused: "refused"
        case .uncertain: "uncertain"
        case .needsReview: "needsReview"
        }
    }
}
