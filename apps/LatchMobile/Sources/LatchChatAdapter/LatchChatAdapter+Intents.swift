import ChatCore
import Foundation
import LatchMobileKit

/// What became of an intent.
public enum LatchChatIntentOutcome: Equatable, Sendable {
    /// The store has acted on it. Its effect arrives in the next snapshot.
    case performed
    /// The conversation moved on since the control was drawn, or the intent
    /// is not allowed. Nothing happened and the draft is unchanged.
    case refused
    /// Not the conversation's business: pickers, recording, the clipboard and
    /// the app's own actions.
    case unhandled
}

extension LatchChatAdapter {
    /// Carries out an intent if it still holds. Everything is checked against
    /// the store as it is now, not as it was when the control was drawn.
    @discardableResult
    public func perform(_ intent: ChatIntent) -> LatchChatIntentOutcome {
        switch intent {
        case .loadOlder:
            store.loadOlder()
            return .performed
        case .loadNewer:
            store.showNewer()
            return .performed
        case .jumpToLatest:
            while store.hasNewerRendered { store.showNewer() }
            return .performed
        case .pickFiles, .recording, .hostAction, .resolveOperation(_, .copyText), .resolveOperation(_, .checkAgain):
            return .unhandled
        default:
            return !isReadOnly && change(intent) ? .performed : .refused
        }
    }

    /// Intents that change the conversation or the draft. False when the
    /// store would not act on it.
    private func change(_ intent: ChatIntent) -> Bool {
        switch intent {
        case .send(let message):
            // The host may have become busy since Send was drawn. That must
            // not turn the tap into a queued message.
            return submit.mode == .send && submitDraft(message)
        case .queue(let message):
            // A host that has become ready takes a queued message at once, so
            // this holds whatever the mode is now.
            return submitDraft(message)
        case .cancelTurn(let turnID):
            guard store.canCancelTurn, turnID == nil || turnID == store.state?.steerTurnId else { return false }
            store.cancelTurn()
            return true
        case .steer(let message, let turnID):
            let text = message.text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard store.steerableTurnID == turnID, store.draft == message.text,
                  store.attachments.isEmpty, message.fileIDs.isEmpty,
                  !text.isEmpty, !text.hasPrefix("/")
            else { return false }
            store.steerDraft(expectedTurnID: turnID)
            return true

        case .steerWaiting(let id, let turnID):
            guard store.steerableTurnID == turnID, canChangeWaiting(id) else { return false }
            store.steerQueuedMessage(id, expectedTurnID: turnID)
            return true
        case .editWaiting(let id):
            guard canChangeWaiting(id) else { return false }
            store.editQueuedMessage(id)
            return true
        case .removeWaiting(let id):
            guard canChangeWaiting(id) else { return false }
            store.removeQueuedMessage(id)
            return true

        case .resolveOperation(let id, let action):
            return resolveOperation(id, action)
        case .removeFile(let id):
            guard !store.isUploadingAttachments,
                  let file = store.attachments.first(where: { $0.id.uuidString == id })
            else { return false }
            store.removeAttachment(file.id)
            return true
        case .answer(let answer):
            return self.answer(answer)

        case .loadOlder, .loadNewer, .jumpToLatest, .pickFiles, .recording, .hostAction:
            return false
        @unknown default:
            return false
        }
    }

    private func submitDraft(_ message: ChatOutgoingMessage) -> Bool {
        let text = message.text.trimmingCharacters(in: .whitespacesAndNewlines)
        let submit = submit
        guard !store.isUploadingAttachments,
              // The store sends every staged file, so they must be the ones
              // the person saw.
              Set(message.fileIDs) == Set(store.attachments.map(\.id.uuidString)),
              !text.isEmpty || !message.fileIDs.isEmpty,
              (message.fileIDs.isEmpty ? submit.message : submit.files).isEnabled,
              !text.hasPrefix("/") || canUseCommands
        else { return false }
        // Cleared first: a failed upload puts the text back.
        if store.draft == message.text { store.draft = "" }
        store.send(text: message.text)
        return true
    }

    private func canChangeWaiting(_ id: String) -> Bool {
        store.waitingMessages.contains { $0.id == id && $0.canChange }
    }

    private func resolveOperation(_ id: String, _ action: ChatOperation.Action) -> Bool {
        guard let operation = ConversationOperationPresentation.rows(for: store.operations).first(where: { $0.id == id })
        else { return false }
        switch action {
        case .edit where operation.actions.contains(.edit):
            store.editOperation(id)
        case .sendAgain where operation.actions.contains(.sendAgain) && store.canSend:
            store.retry(id)
        case .dismiss where operation.actions.contains(.dismiss):
            store.dismissOperation(id)
        default:
            return false
        }
        return true
    }

    private func answer(_ answer: ChatRequestAnswer) -> Bool {
        guard store.canResolve,
              store.resolveAttempt(for: answer.requestID)?.isInFlight != true,
              let item = store.pendingRequest,
              let request = ConversationProjection.project(items: [item], state: store.state).pendingRequest,
              request.requestId == answer.requestID,
              let resolution = ChatRequestMapping(request: request).resolution(for: answer.content)
        else { return false }
        switch resolution {
        case .choice(let choice):
            store.resolve(requestID: request.requestId, choice: choice)
        case .option(let id, let text, let form):
            store.resolve(requestID: request.requestId, optionID: id, text: text, form: form)
        case .answers(let answers):
            store.resolve(requestID: request.requestId, answers: answers)
        }
        return true
    }
}
