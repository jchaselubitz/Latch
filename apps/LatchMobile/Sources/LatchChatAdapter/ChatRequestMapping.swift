import ChatCore
import Foundation
import LatchMobileKit

/// Whether the pending request can be answered from here, as the store says.
struct ChatAnswerAvailability {
    var isReadOnly: Bool
    var canResolve: Bool
    var reason: String?
}

/// One request in both directions: what it offers, and what an answer to it
/// means to the Hub. Both read the same options, so a button can only answer
/// with something the host sent.
struct ChatRequestMapping {
    /// An answer in the shapes `ConversationStore` resolves with.
    enum Resolution: Equatable {
        case choice(String)
        case option(id: String, text: String?, form: [String: ConversationJSONValue]?)
        case answers([String: String])
    }

    /// The longest typed reply the host takes, in UTF-8 bytes.
    static let maximumTextBytes = 4096

    private static let openURL = "open_url"
    private static let submitForm = "submit_form"
    /// Marks an option made from a plain choice, which has no identifier.
    private static let choicePrefix = "choice:"

    let request: ConversationRequestPresentation

    func chatRequest(_ availability: ChatAnswerAvailability) -> ChatRequest {
        let options = options
        let questions = questions
        let link = link
        let form = form

        var answering = ChatControl.absent
        var answerElsewhere: String?
        var fallback: String?
        if request.isAwaitingAnswer, !availability.isReadOnly {
            let terminalOnly = "This request can only be answered at the terminal."
            if request.metadata?.answerable == false {
                answerElsewhere = "Answer at terminal"
                fallback = request.metadata?.reason.map(ConversationSentence.make) ?? terminalOnly
            } else if options.isEmpty, questions.isEmpty, link == nil, !isForm || form == nil {
                answerElsewhere = "Answer at terminal"
                fallback = isForm ? Self.unsupportedForm : terminalOnly
            } else {
                answering = availability.canResolve ? .enabled : .disabled(
                    reason: availability.reason.map(ConversationSentence.make) ?? "Answering is unavailable right now."
                )
                if isForm, form == nil { fallback = Self.unsupportedForm }
            }
        }

        return ChatRequest(
            id: request.id,
            requestID: request.requestId,
            kind: kind,
            prompt: request.prompt,
            details: details,
            isAwaitingAnswer: request.isAwaitingAnswer,
            answering: answering,
            answerElsewhere: answerElsewhere,
            fallback: fallback,
            options: options,
            questions: questions,
            form: form?.chatForm,
            link: link,
            maximumTextBytes: Self.maximumTextBytes,
            outcome: outcome,
            answer: request.answer.map(Self.answerStatus)
        )
    }

    /// Nil when the answer is not one this request offers, or is incomplete.
    func resolution(for content: ChatRequestAnswer.Content) -> Resolution? {
        switch content {
        case .option(let id, let text):
            if id == Self.openURL {
                return link?.optionID == id ? .option(id: id, text: nil, form: nil) : nil
            }
            guard let option = options.first(where: { $0.id == id }) else { return nil }
            switch option.needs {
            case .form:
                return nil
            case .text:
                guard let text = text.flatMap(Self.reply) else { return nil }
                return .option(id: id, text: text, form: nil)
            case .nothing:
                if let choice = plainChoices.first(where: { Self.choicePrefix + $0 == id }) { return .choice(choice) }
                return .option(id: id, text: nil, form: nil)
            }
        case .form(let optionID, let values):
            guard options.contains(where: { $0.id == optionID && $0.needs == .form }),
                  let form = form?.submission(values) else { return nil }
            return .option(id: optionID, text: nil, form: form)
        case .questions(let answers):
            let replies = answers.compactMap { answer in Self.reply(answer.text).map { (answer.questionID, $0) } }
            guard !questions.isEmpty, replies.count == questions.count,
                  Set(replies.map(\.0)) == Set(questions.map(\.id)) else { return nil }
            return .answers(Dictionary(replies, uniquingKeysWith: { first, _ in first }))
        }
    }

    private static func reply(_ text: String) -> String? {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty || text.utf8.count > maximumTextBytes ? nil : text
    }

    // MARK: - What it offers

    /// The host's options, where this version knows how to read them. `other`
    /// is a known generic kind; future kinds fall back to the plain choices.
    private var hostOptions: [ConversationRequestOption] {
        guard semanticKind != nil || request.metadata?.requestKind == "other" else { return [] }
        var seen = Set<String>()
        return (request.metadata?.options ?? []).filter { seen.insert($0.id).inserted }
    }

    /// Plain choices that no option already covers.
    private var plainChoices: [String] {
        let labels = hostOptions.map(\.label)
        var seen = Set<String>()
        return request.choices.filter { choice in
            !labels.contains { $0.caseInsensitiveCompare(choice) == .orderedSame } && seen.insert(choice).inserted
        }
    }

    private var options: [ChatRequestOption] {
        hostOptions.filter { $0.id != Self.openURL }.map { option in
            let needs: ChatRequestOption.Requirement =
                option.id == Self.submitForm ? .form : option.requiresText == true ? .text : .nothing
            return ChatRequestOption(id: option.id, label: option.label, needs: needs)
        } + plainChoices.map { ChatRequestOption(id: Self.choicePrefix + $0, label: $0, isPlainChoice: true) }
    }

    /// Questions are told apart by their text, on the wire too. With two the
    /// same there is no way to answer both, so none are offered.
    private var questions: [ChatQuestion] {
        guard Set(request.questions.map(\.question)).count == request.questions.count else { return [] }
        return request.questions.map { question in
            var labels = Set<String>()
            return ChatQuestion(
                id: question.question,
                header: question.header,
                text: question.question,
                options: question.options.filter { labels.insert($0.label).inserted }.map {
                    ChatQuestion.Option(label: $0.label, description: $0.description)
                },
                allowsMultiple: question.multiSelect
            )
        }
    }

    private static let unsupportedForm = "Complete this form at the terminal."

    private var isForm: Bool { semanticKind == .elicitationForm }

    private var form: ChatFormSchema? {
        // A form that also wants a typed reply has no single control.
        guard isForm, !hostOptions.contains(where: { $0.id == Self.submitForm && $0.requiresText == true })
        else { return nil }
        return ChatFormSchema(request.metadata?.details?["schema"]?.object)
    }

    /// Only a plain web address with a host, and without credentials in it.
    private var link: ChatRequestLink? {
        guard semanticKind == .elicitationURL || semanticKind == .signIn || semanticKind == .browser,
              let raw = detail("url"),
              let url = URL(string: raw),
              url.scheme.map({ ["https", "http"].contains($0.lowercased()) }) == true,
              url.host?.isEmpty == false, url.user == nil, url.password == nil else { return nil }
        let option = hostOptions.first { $0.id == Self.openURL }
        return ChatRequestLink(url: url, label: option?.label ?? "Open link", optionID: option?.id)
    }

    // MARK: - What it says

    private enum SemanticKind: String {
        case command, network, permissions, browser, question
        case fileChange = "file_change"
        case sandboxEscalation = "sandbox_escalation"
        case mcpTool = "mcp_tool"
        case appAccess = "app_access"
        case planApproval = "plan_approval"
        case elicitationForm = "elicitation_form"
        case elicitationURL = "elicitation_url"
        case signIn = "sign_in"
    }

    private var semanticKind: SemanticKind? { request.metadata?.requestKind.flatMap(SemanticKind.init(rawValue:)) }

    private var kind: ChatRequestKind {
        switch semanticKind {
        case .command: .command
        case .fileChange: .fileChange
        case .network: .network
        case .permissions, .sandboxEscalation: .additionalPermissions
        case .mcpTool: .tool
        case .appAccess: .appAccess
        case .browser: .browser
        case .question: .question
        case .planApproval: .planApproval
        case .elicitationForm: .form
        case .elicitationURL: .link
        case .signIn: .signIn
        case nil: request.kind == .permission ? .permission : .question
        }
    }

    private func detail(_ key: String) -> String? { request.metadata?.details?[key]?.string }

    private var details: [ChatRequestDetail] {
        switch semanticKind {
        case .command:
            return (detail("command").map { [ChatRequestDetail(id: "command", content: .code($0))] } ?? [])
                + fields(("Working directory", "cwd"), ("Sandbox", "sandbox"), ("Action", "action"), ("Reason", "reason"))
                + lines("fileSystemScope") + lines("networkScope")
        case .fileChange:
            return fields(("Write access under", "grantRoot"), ("Reason", "reason"))
                + lines("paths")
                + (detail("diff").map { [ChatRequestDetail(id: "diff", content: .diff($0))] } ?? [])
                + changes
        case .network:
            return fields(
                ("Host", "host"), ("Protocol", "protocol"), ("Command", "command"),
                ("Working directory", "cwd"), ("Reason", "reason")
            )
        case .permissions, .sandboxEscalation:
            return fields(("Reason", "reason"), ("Working directory", "cwd"), ("Scope", "scope"))
                + lines("fileSystemScope") + lines("networkScope")
        case .mcpTool:
            return fields(("App", "connectorName"), ("Server", "server"), ("Tool", "tool"), ("Arguments", "argumentsSummary"))
        case .appAccess:
            return fields(
                ("App", "appName"), ("Bundle identifier", "appId"), ("Server", "server"),
                ("Tool", "tool"), ("Scope", "scope")
            )
        case .browser:
            return fields(("Origin", "origin"), ("Action", "action"), ("Access lifetime", "scope"))
        case .planApproval:
            return fields(("Plan file", "planPath")) + (detail("planMarkdown").map {
                [ChatRequestDetail(id: "planMarkdown", content: .document(title: "Plan", markdown: $0))]
            } ?? [])
        case .elicitationForm, .elicitationURL:
            return fields(("Message", "message"))
        case .signIn:
            return fields(("Service", "service"))
        case .question, nil:
            return []
        }
    }

    /// Labelled values, leaving out any that only repeat the prompt.
    private func fields(_ fields: (label: String, key: String)...) -> [ChatRequestDetail] {
        fields.compactMap { label, key in
            guard let value = detail(key), !value.isEmpty, value != request.prompt else { return nil }
            return ChatRequestDetail(id: key, content: .field(label: label, value: value))
        }
    }

    private func lines(_ key: String) -> [ChatRequestDetail] {
        (request.metadata?.details?[key]?.array ?? []).compactMap(\.string).enumerated().map { index, value in
            ChatRequestDetail(id: "\(key).\(index)", content: .line(value))
        }
    }

    private var changes: [ChatRequestDetail] {
        (request.metadata?.details?["changes"]?.array ?? []).enumerated().flatMap { index, change -> [ChatRequestDetail] in
            let summary = change.object?["summary"]?.string
            let diff = change.object?["diff"]?.string
            if let path = change.object?["path"]?.string {
                let change = ChatFileChange(path: path, summary: summary, diff: diff)
                return [ChatRequestDetail(id: "changes.\(index)", content: .fileChange(change))]
            }
            return (summary.map { [ChatRequestDetail(id: "changes.\(index).summary", content: .line($0))] } ?? [])
                + (diff.map { [ChatRequestDetail(id: "changes.\(index).diff", content: .diff($0))] } ?? [])
        }
    }

    /// How a settled request ended, and where: "Allowed once on phone".
    private var outcome: String? {
        guard let settled = request.status.outcome else { return nil }
        let source: String? = switch request.metadata?.resolvedBy {
        case "phone": "on phone"
        case "terminal": "at terminal"
        case "policy": "by policy"
        case "hook": "by hook"
        default: nil
        }
        let label = request.metadata?.decision.map { decision in
            switch decision.split(separator: "-", maxSplits: 1).first.map(String.init) ?? decision {
            case "allow_once": "Allowed once"
            case "allow_session": "Allowed for session"
            case "allow_always": "Always allowed"
            case "deny", "deny_with_feedback": "Denied"
            case "deny_always": "Always denied"
            case "approve_plan": "Plan approved"
            case "reject_plan_with_feedback": "Plan rejected"
            case "cancel": "Cancelled"
            case "submit_form", "submitted": "Submitted"
            default: decision.replacingOccurrences(of: "_", with: " ").capitalized
            }
        }
        let text = label ?? (request.metadata?.resolvedBy == "timeout" ? "Timed out" : settled)
        return source.map { "\(text) \($0)" } ?? text
    }

    private static func answerStatus(_ answer: ConversationRequestAnswerPresentation) -> ChatAnswerStatus {
        let outcome: ChatAnswerStatus.Outcome = switch answer.outcome {
        case .submitting: .submitting
        case .submitted: .submitted
        case .refused(let reason): .refused(reason)
        case .uncertain(let reason): .uncertain(reason)
        case .notSent(let reason): .notSent(reason)
        }
        return ChatAnswerStatus(choice: answer.choice, outcome: outcome)
    }
}
