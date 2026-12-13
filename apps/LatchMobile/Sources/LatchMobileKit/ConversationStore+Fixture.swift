#if DEBUG
import Foundation

extension ConversationStore {
    /// A conversation in one state with nothing behind it, for previews and
    /// screenshots. It is never started and keeps nothing on disk, so a
    /// message sent from it goes nowhere.
    public static func fixture(
        sessionID: String,
        items: [ConversationItem],
        state: ConversationState?,
        socketState: ConversationSocketState = .open,
        connectionError: String? = nil,
        hasMoreBefore: Bool = false,
        operations: [ConversationOperation] = [],
        resolveAttempts: [ConversationResolveAttempt] = [],
        queuedMessages: [ConversationQueuedMessage] = []
    ) -> ConversationStore {
        let store = ConversationStore(
            sessionID: sessionID,
            gateway: LatchGateway(link: GatewayLink(url: URL(string: "http://127.0.0.1")!, token: "")),
            operationRetentionSeconds: 0,
            storage: MemoryConversationStoreStorage()
        )
        store.transcript.replaceAll(items)
        store.renderedEnd = store.transcript.count
        store.publishRenderedItems()
        store.state = state
        store.operationEpoch = state == nil ? nil : "fixture"
        store.socketState = socketState
        store.connectionError = connectionError
        store.hasMoreBefore = hasMoreBefore
        store.operations = operations
        store.resolveAttempts = resolveAttempts
        store.queuedMessages = queuedMessages
        return store
    }
}
#endif
