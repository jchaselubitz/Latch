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
    ///
    /// A screen without a staged quote uses this; a quoted send through it
    /// is refused.
    @discardableResult
    public func perform(_ intent: ChatIntent) -> LatchChatIntentOutcome {
        var none = LatchChatQuoteSlot()
        return perform(intent, quote: &none)
    }

    /// Carries out an intent with the screen's staged quote beside the draft.
    /// A quoted send goes only directly and clears `quote` with the draft once
    /// the store takes it. Taking a sent or waiting message back into the
    /// draft is refused while a quote is staged, so the quote is never lost
    /// and never frames text the person did not ask about.
    @discardableResult
    public func perform(_ intent: ChatIntent, quote: inout LatchChatQuoteSlot) -> LatchChatIntentOutcome {
        perform(intent, quote: &quote, offeredSubmitMode: nil)
    }

    /// Validates Queue against the submit mode from the same snapshot that drew the button.
    @discardableResult
    public func perform(
        _ intent: ChatIntent,
        quote: inout LatchChatQuoteSlot,
        offeredSubmitMode: ChatSubmitControl.Mode?
    ) -> LatchChatIntentOutcome {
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
            return !isReadOnly && change(intent, quote: &quote, offeredSubmitMode: offeredSubmitMode)
                ? .performed : .refused
        }
    }

    /// Explains an immediate refusal to the app. No operation was submitted,
    /// so there will be no receipt for the conversation to display.
    public func refusalExplanation(for intent: ChatIntent, conversationChanged: Bool = false) -> String? {
        let explanation: String
        switch intent {
        case .send:
            explanation = store.sendNowBlockedReason ?? "Your message changed. Review it and try Send again."
        case .steer(_, let turnID), .steerWaiting(_, let turnID):
            if turnID != store.state?.steerTurnId {
                explanation = "The selected turn can no longer be steered."
            } else {
                explanation = store.steerHoldReason ?? "This message can no longer be steered. Review it and try again."
            }
        case .cancelTurn(let turnID):
            explanation = turnID != store.state?.steerTurnId
                ? "The selected turn can no longer be stopped." : "This turn cannot be stopped right now."
        default:
            return nil
        }
        if conversationChanged { return "The conversation changed. Use the current controls to try again." }
        if isReadOnly { return "This device can no longer change this conversation." }
        return explanation
    }

    /// Intents that change the conversation or the draft. False when the
    /// store would not act on it.
    private func change(
        _ intent: ChatIntent, quote slot: inout LatchChatQuoteSlot, offeredSubmitMode: ChatSubmitControl.Mode?
    ) -> Bool {
        switch intent {
        case .send(let message) where message.quote != nil:
            guard let quote = message.quote else { return false }
            return submitQuoted(message, quote: quote, slot: &slot)
        case .queue(let message) where message.quote != nil, .steer(let message, _) where message.quote != nil:
            // A quoted question never waits and is never steered.
            return false
        case .send(let message):
            // The host may have become busy since Send was drawn, or files
            // may finish uploading after it did. Neither may turn the tap
            // into a queued message: it sends now or not at all.
            guard submit.mode == .send, isCurrentDraft(message) else { return false }
            let text = message.text
            guard store.sendNow(text: text) else { return false }
            if store.draft == text { store.draft = "" }
            return true
        case .queue(let message):
            guard slot.quote(in: quoteScope) == nil, isCurrentDraft(message),
                  message.fileIDs.isEmpty else { return false }
            let taken = switch offeredSubmitMode ?? submit.mode {
            case .queueOnHost: store.queueOnHost(text: message.text)
            case .queueOnDevice: store.queueOnDevice(text: message.text)
            case .send: store.sendNow(text: message.text)
            }
            if taken { store.draft = "" }
            return taken
        case .cancelTurn(let turnID):
            // Only the turn the control was drawn for: a late tap must not
            // stop a newer one.
            guard store.canCancelTurn, turnID == store.state?.steerTurnId else { return false }
            store.cancelTurn()
            return true
        case .steer(let message, let turnID):
            let text = message.text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard slot.quote(in: quoteScope) == nil, store.steerableTurnID == turnID, store.draft == message.text,
                  store.attachments.isEmpty, !store.isUploadingAttachments, message.fileIDs.isEmpty,
                  !text.isEmpty, !text.hasPrefix("/"), !text.hasPrefix("!"),
                  text.utf8.count <= ConversationStore.maximumMessageBytes
            else { return false }
            store.steerDraft(expectedTurnID: turnID)
            return true

        case .steerWaiting(let id, let turnID):
            return store.steerQueuedMessage(id, expectedTurnID: turnID)
        case .editWaiting(let id):
            // Returned text must not mix with a quote, files, a request or a
            // message on its way. Refused, everything stays as it was.
            guard canChangeWaiting(id), canTakeTextBack(quote: slot) else { return false }
            store.editQueuedMessage(id)
            return true
        case .removeWaiting(let id):
            guard canChangeWaiting(id) else { return false }
            store.removeQueuedMessage(id)
            return true

        case .resolveOperation(let id, let action):
            if action == .edit, !canTakeTextBack(quote: slot) { return false }
            return resolveOperation(id, action)
        #if LATCH_CHATKIT_MESSAGE_ACTIONS
        case .useAsDraft(let id, let text):
            guard useAsDraftControl(quote: slot).isEnabled,
                  snapshot.turns.contains(where: { turn in
                      guard let prompt = turn.prompt else { return false }
                      return prompt.id == id && prompt.role == .user && prompt.envelope == nil
                          && prompt.text.utf8.elementsEqual(text.utf8)
                  })
            else { return false }
            store.draft = ChatDraft.appending(text, to: store.draft)
            return true
        #endif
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

    /// Whether `message` is exactly what is staged now: the draft as typed and
    /// the files on screen, allowed by the current submit control. A second
    /// tap after the first cleared the draft is not; nor is a tap whose text
    /// the person has since changed.
    private func isCurrentDraft(_ message: ChatOutgoingMessage) -> Bool {
        let text = message.text.trimmingCharacters(in: .whitespacesAndNewlines)
        let submit = submit
        return !store.isUploadingAttachments
            && store.draft == message.text
            // The store sends every staged file, so they must be the ones
            // the person saw.
            && Set(message.fileIDs) == Set(store.attachments.map(\.id.uuidString))
            && (!text.isEmpty || !message.fileIDs.isEmpty)
            && (message.fileIDs.isEmpty ? submit.message : submit.files).isEnabled
            && (!text.hasPrefix("/") || canUseCommands)
    }

    private func canChangeWaiting(_ id: String) -> Bool {
        store.waitingMessages.contains { $0.id == id && $0.canChange && $0.activity == .waiting }
    }

    /// Whether text can come back into the draft now: no quote staged in this
    /// conversation, and nothing the store knows of in the way.
    private func canTakeTextBack(quote slot: LatchChatQuoteSlot) -> Bool {
        slot.quote(in: quoteScope) == nil && store.draftConflict == nil
    }

    #if LATCH_CHATKIT_MESSAGE_ACTIONS
    func useAsDraftControl(quote slot: LatchChatQuoteSlot) -> ChatControl {
        guard !isReadOnly, store.isWritable else { return .absent }
        if let reason = store.draftConflict { return .disabled(reason: reason) }
        if slot.quote(in: quoteScope) != nil {
            return .disabled(reason: "Send or remove the quote before editing.")
        }
        if store.isReturningText {
            return .disabled(reason: "Wait for the queued message to return to your draft.")
        }
        if store.operations.contains(where: { $0.status == .sending }) {
            return .disabled(reason: "Wait for the current message to finish sending.")
        }
        return .enabled
    }
    #endif

    private func resolveOperation(_ id: String, _ action: ChatOperation.Action) -> Bool {
        if let refusal = store.hostQueueRefusals.first(where: { Self.hostQueueRefusalRowID($0.id) == id }) {
            switch action {
            case .edit: return store.resolveHostQueueRefusal(refusal.id, edit: true)
            case .dismiss: return store.resolveHostQueueRefusal(refusal.id, edit: false)
            default: return false
            }
        }
        if let returned = store.returnedTexts.first(where: { Self.returnedTextRowID($0.id) == id }) {
            switch action {
            case .edit: return store.adoptReturnedText(returned.id)
            case .dismiss:
                store.discardReturnedText(returned.id)
                return true
            default: return false
            }
        }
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
