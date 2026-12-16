import ChatCore
import Foundation
import LatchMobileKit

/// Projected turns to ChatCore's. Grouping, ordering and which request is
/// pending are `ConversationProjection`'s decisions; this only restates them,
/// and keeps every identifier it was given.
struct ChatTranscriptMapping {
    let appName: String
    let answering: ChatAnswerAvailability

    func turn(_ turn: ConversationTurnPresentation) -> ChatTurn {
        ChatTurn(
            id: turn.id,
            prompt: turn.prompt.map(message),
            entries: turn.entries.map(entry),
            isNewest: turn.isNewest
        )
    }

    func request(_ request: ConversationRequestPresentation) -> ChatRequest {
        ChatRequestMapping(request: request).chatRequest(answering)
    }

    private func entry(_ entry: ConversationTurnEntry) -> ChatEntry {
        switch entry {
        case .message(let message):
            .message(self.message(message))
        case .activity(let group):
            .activity(ChatActivityGroup(id: group.id, tools: group.tools.map { tool in
                let status: ChatToolStatus = switch tool.status {
                case .running: .running
                case .succeeded: .succeeded
                case .failed: .failed
                case .other(let value): .other(value)
                }
                return ChatTool(id: tool.id, name: tool.name, summary: tool.summary, status: status)
            }))
        case .agentActivity(let node):
            .event(event(node))
        case .request(let request):
            .request(self.request(request))
        case .unrecognized(let id, _):
            .placeholder(ChatPlaceholder(id: id, text: placeholderText))
        }
    }

    private var placeholderText: String { "This item needs a newer version of \(appName) to display." }

    private func message(_ message: ConversationMessagePresentation) -> ChatMessage {
        let role: ChatMessageRole = switch message.role {
        case .user: .user
        case .assistant: .assistant
        case .other(let value): .other(value)
        }
        return ChatMessage(id: message.id, role: role, text: message.text, delivery: delivery(message))
    }

    private func delivery(_ message: ConversationMessagePresentation) -> ChatDelivery? {
        switch message.pendingDelivery {
        case .ambiguous: return .unknown
        case .manualReview: return .notConfirmed
        case .refused: return .notSent
        case .queued: return .queued
        case .sending, nil: break
        }
        return switch message.status {
        case .submitted: .sending
        case .queued: .queued
        case .failed: .notDelivered
        case .observed, .partial, .complete: nil
        }
    }

    // MARK: - Agent events

    private func event(_ node: ConversationActivityNode) -> ChatAgentEvent {
        ChatAgentEvent(id: node.id, content: content(node.item), children: node.children.map(event))
    }

    private func content(_ item: ConversationItem) -> ChatAgentEvent.Content {
        switch item.kind {
        case .subagent(_, let type, let status, let summary, _):
            .subagent(ChatSubagent(name: type, progress: progress(status), summary: summary))
        case .taskList(let tasks):
            .checklist(ChatChecklist(title: "Tasks", steps: tasks.map(step)))
        case .planUpdate(let steps):
            .checklist(ChatChecklist(title: "Plan", steps: steps.map(step)))
        case .reasoningSummary(let text):
            .reasoning(text)
        case .notice(let kind, let text):
            .notice(ChatAgentNotice(kind: noticeKind(kind), label: kind.activityLabel, text: text))
        case .fileChange(let path, let diff, _):
            .fileChange(ChatFileChange(path: path, diff: diff.isEmpty ? nil : diff))
        // The rest appear only inside a subagent.
        case .message(let role, let text, _):
            .message(ChatMessage(id: item.id, role: messageRole(role), text: text))
        case .tool(let name, let summary, let status, _):
            .tool(ChatTool(id: item.id, name: name, summary: summary, status: toolStatus(status)))
        case .request(_, _, let prompt, _, let status, _, let metadata):
            .request(ChatNestedRequest(prompt: prompt, outcome: (metadata?.decision ?? status).activityLabel))
        case .unrecognized:
            .placeholder(placeholderText)
        }
    }

    private func step(_ step: ConversationActivityStep) -> ChatChecklist.Step {
        ChatChecklist.Step(id: step.id, title: step.title, progress: progress(step.status))
    }

    private func progress(_ status: String) -> ChatProgress {
        let state: ChatProgress.State = switch status {
        case "completed", "complete", "succeeded", "done": .succeeded
        case "running", "in_progress": .running
        case "failed", "cancelled": .failed
        default: .waiting
        }
        return ChatProgress(state, label: status.activityLabel)
    }

    private func noticeKind(_ kind: String) -> ChatAgentNotice.Kind {
        switch kind {
        case "rate_limit", "billing_error", "api_error": .problem
        case "model_switch": .modelChange
        case "compaction": .compaction
        default: .information
        }
    }

    private func messageRole(_ role: String) -> ChatMessageRole {
        switch role {
        case "user": .user
        case "assistant": .assistant
        default: .other(role)
        }
    }

    private func toolStatus(_ status: String) -> ChatToolStatus {
        switch status {
        case "running": .running
        case "succeeded": .succeeded
        case "failed": .failed
        default: .other(status)
        }
    }
}

extension String {
    /// A wire value as words: `in_progress` reads "In Progress". Shared by the
    /// adapter's mapping files.
    var activityLabel: String { replacingOccurrences(of: "_", with: " ").capitalized }
}
