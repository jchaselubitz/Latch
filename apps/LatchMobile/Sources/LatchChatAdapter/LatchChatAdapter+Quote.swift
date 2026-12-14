import ChatCore
import Foundation
import LatchMobileKit

/// The one conversation a staged quote may travel in: this store, its
/// session, and the generation of the transcript it was selected from.
///
/// A new generation is a replaced transcript, and a new store is a new
/// pairing, so either one leaves a quote behind. Reconnecting and paging keep
/// the scope, so a quote survives both.
public struct LatchChatQuoteScope: Hashable, Sendable {
    let store: ObjectIdentifier
    let sessionID: String
    let generation: String
}

/// A quote staged beside a store's draft. The screen keeps it, and it is
/// only ever read back in the scope it was staged in: after a switch, a
/// replaced transcript or a new pairing it is gone, even if the screen still
/// holds it. It is never written to disk.
public struct LatchChatQuoteSlot: Equatable, Sendable {
    private struct Staged: Equatable, Sendable {
        let quote: ChatQuote
        let scope: LatchChatQuoteScope
    }

    private var staged: Staged?

    public init() {}

    /// The staged quote, if it belongs to `scope`.
    public func quote(in scope: LatchChatQuoteScope?) -> ChatQuote? {
        guard let staged, let scope, staged.scope == scope, staged.quote.conversationID == scope.sessionID
        else { return nil }
        return staged.quote
    }

    /// Stages `quote` in `scope`, replacing any other. Without a scope, or
    /// for a quote selected in another session, nothing is staged.
    public mutating func stage(_ quote: ChatQuote?, in scope: LatchChatQuoteScope?) {
        guard let quote, let scope, quote.conversationID == scope.sessionID else {
            staged = nil
            return
        }
        staged = Staged(quote: quote, scope: scope)
    }

    public mutating func clear() { staged = nil }
}

extension LatchChatAdapter {
    /// Where a quote may be staged now, or nil when quoting is off: the
    /// conversation is read-only or has no transcript generation yet.
    public var quoteScope: LatchChatQuoteScope? {
        guard !isReadOnly, let generation = store.generation else { return nil }
        return LatchChatQuoteScope(store: ObjectIdentifier(store), sessionID: store.sessionID, generation: generation)
    }

    /// Quoting as ChatKit offers it. The whole outgoing body, framing
    /// included, is held to the Hub's limit.
    var quoting: ChatQuoting {
        guard quoteScope != nil else { return ChatQuoting() }
        // Text on its way back from the queue joins the draft when it lands;
        // a quote staged meanwhile would frame it without the person seeing.
        let control: ChatControl = store.isReturningText
            ? .disabled(reason: "Wait for the queued message to return to your draft.") : .enabled
        return ChatQuoting(control: control, messageByteLimit: ConversationStore.maximumMessageBytes)
    }

    /// Sends a question with its quote as one plain message, directly, or
    /// does nothing.
    ///
    /// Everything is checked against what is staged now: the quote must be
    /// the one in `slot` for this conversation and generation, the question
    /// must still be the draft, and the store must take the message directly.
    /// The submit mode alone is not enough, because `send(text:)` falls back
    /// to this phone's queue. The draft and the quote are cleared only once
    /// the store has taken the message; until then both stay as they were.
    func submitQuoted(_ message: ChatOutgoingMessage, quote: ChatQuote, slot: inout LatchChatQuoteSlot) -> Bool {
        guard let scope = quoteScope,
              slot.quote(in: scope) == quote,
              store.draft == message.text,
              message.fileIDs.isEmpty,
              quoting.sendingProblem(
                  question: message.text, quote: quote,
                  stagedFileCount: store.attachments.count, mode: submit.mode
              ) == nil
        else { return false }
        // Written once, from the same question and quote that were checked.
        let body = ChatQuoteFormat.body(question: message.text, quote: quote)
        guard store.sendDirectly(text: body) else { return false }
        store.draft = ""
        slot.clear()
        return true
    }
}
