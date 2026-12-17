import Foundation

@testable import LatchMobileKit

/// A gateway pointed at a loopback address nothing listens on. Store tests
/// drive the store through `receive` and never open its socket.
func makeTestGateway() throws -> LatchGateway {
    LatchGateway(link: try GatewayLink(address: "http://127.0.0.1:8787", token: ""))
}

/// The store every conversation test builds: a 60-second operation retention
/// and, unless the test supplies its own, a fresh in-memory cache.
@MainActor
func makeTestConversationStore(
    sessionID: String,
    storage: any ConversationStoreStorage = MemoryConversationStoreStorage(),
    attachmentUploader: (any ConversationAttachmentUploading)? = nil
) throws -> ConversationStore {
    ConversationStore(
        sessionID: sessionID,
        gateway: try makeTestGateway(),
        operationRetentionSeconds: 60,
        storage: storage,
        attachmentUploader: attachmentUploader
    )
}
