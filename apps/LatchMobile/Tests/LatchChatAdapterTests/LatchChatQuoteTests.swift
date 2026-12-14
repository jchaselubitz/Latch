import ChatCore
import XCTest

@testable import LatchChatAdapter
@testable import LatchMobileKit

/// A question about a quoted passage, from the composer to the socket: it
/// goes only directly, as one plain body written by `ChatQuoteFormat`, and
/// only in the conversation and generation it was staged in.
@MainActor
final class LatchChatQuoteTests: XCTestCase {
    private static let excerpt = "    let count = 2\n\n\tpublish(count) // 🚀 é"
    private static let question = "  Why is count published here?\n"

    private final class RecordingConnection: ConversationSocketConnection, @unchecked Sendable {
        private let lock = NSLock()
        private var messages: [String] = []
        var sent: [String] { lock.withLock { messages } }

        func receive() async throws -> Data {
            try await Task.sleep(for: .seconds(60))
            throw CancellationError()
        }

        func send(_ text: String) async throws { lock.withLock { messages.append(text) } }
        func cancel() {}
    }

    private func decode<T: Decodable>(_ json: String) throws -> T {
        try JSONDecoder().decode(T.self, from: Data(json.utf8))
    }

    private func state(_ phase: String = "idle", send: Bool = true, extra: String = "") throws -> ConversationState {
        try decode("""
        {"phase":"\(phase)","sendMessage":{"enabled":\(send)},"resolveRequest":{"enabled":false}\(extra)}
        """)
    }

    private func reply() throws -> ConversationItem {
        try decode("""
        {"id":"a1","ordinal":1,"createdAt":"now","kind":{"type":"message","role":"assistant",
         "text":"```swift\\n    let count = 2\\n```","status":"observed"}}
        """)
    }

    private func store(
        sessionID: String = "ses", generation: String = "g", state: ConversationState? = nil
    ) throws -> ConversationStore {
        let store = ConversationStore(
            sessionID: sessionID,
            gateway: LatchGateway(link: try GatewayLink(address: "http://127.0.0.1:8787", token: "")),
            operationRetentionSeconds: 60,
            storage: MemoryConversationStoreStorage()
        )
        snapshot(store, generation: generation, revision: 1, items: [try reply()], state: try state ?? self.state())
        return store
    }

    private func snapshot(
        _ store: ConversationStore, generation: String = "g", revision: UInt64,
        items: [ConversationItem], state: ConversationState
    ) {
        store.receive(.message(.snapshot(ConversationSnapshot(
            generation: generation, revision: revision, operationEpoch: "e", items: items,
            state: state, hasMoreBefore: false, reason: nil
        ))))
    }

    /// Opens a socket that records every frame, as the store would.
    private func connect(_ store: ConversationStore) async throws -> RecordingConnection {
        let connection = RecordingConnection()
        let opened = expectation(description: "open")
        let socket = ConversationSocket(makeConnection: { _ in connection }, eventHandler: { event in
            if case .state(.open) = event { opened.fulfill() }
        })
        await socket.start(position: ConversationResumePosition())
        await fulfillment(of: [opened], timeout: 2)
        store.socket = socket
        store.receive(.state(.open))
        return connection
    }

    private func sentFrames(_ connection: RecordingConnection, count: Int) async throws -> [[String: Any]] {
        for _ in 0..<200 where connection.sent.count < count {
            try await Task.sleep(for: .milliseconds(10))
        }
        return try connection.sent.map {
            try XCTUnwrap(JSONSerialization.jsonObject(with: Data($0.utf8)) as? [String: Any])
        }
    }

    private func stage(_ adapter: LatchChatAdapter, sessionID: String = "ses") throws -> (ChatQuote, LatchChatQuoteSlot) {
        let quote = ChatQuote(conversationID: sessionID, messageID: "a1", text: Self.excerpt)
        var slot = LatchChatQuoteSlot()
        slot.stage(quote, in: try XCTUnwrap(adapter.quoteScope))
        XCTAssertEqual(slot.quote(in: adapter.quoteScope), quote)
        return (quote, slot)
    }

    private func composer(_ adapter: LatchChatAdapter) throws -> ChatComposerState {
        guard case .composer(let composer) = adapter.snapshot.input else { throw CocoaError(.coderInvalidValue) }
        return composer
    }

    // MARK: - Offer

    func testQuotingIsOfferedWithTheHubLimitAndNotToAReader() throws {
        let store = try store()
        let quoting = try composer(LatchChatAdapter(store: store)).quoting
        XCTAssertEqual(quoting.control, .enabled)
        XCTAssertEqual(quoting.messageByteLimit, 16 * 1024)

        let reader = LatchChatAdapter(store: store, host: LatchChatHost(
            readOnly: ChatNotice(id: "read-only", kind: .readOnly, title: "Read only")
        ))
        XCTAssertNil(reader.quoteScope)
        XCTAssertNil(reader.snapshot.input.composerState)
    }

    // MARK: - Sending

    func testTheSocketCarriesExactlyTheFormattedBodyOnceAndTheDraftClears() async throws {
        let store = try store()
        let connection = try await connect(store)
        let adapter = LatchChatAdapter(store: store)
        var (quote, slot) = try stage(adapter)
        store.draft = Self.question

        let message = ChatOutgoingMessage(text: Self.question, quote: quote)
        XCTAssertEqual(adapter.perform(.send(message), quote: &slot), .performed)

        let body = "Quoted excerpt\n>     let count = 2\n> \n> \tpublish(count) // 🚀 é\n\nWhy is count published here?"
        XCTAssertEqual(ChatQuoteFormat.body(question: Self.question, quote: quote), body)
        let frames = try await sentFrames(connection, count: 1)
        XCTAssertEqual(frames.count, 1)
        XCTAssertEqual(frames.first?["type"] as? String, "send_message")
        let sent = try XCTUnwrap(frames.first?["text"] as? String)
        XCTAssertEqual(Array(sent.utf8), Array(body.utf8))
        XCTAssertEqual(store.operations.map(\.text), [body])
        XCTAssertTrue(store.queuedMessages.isEmpty)
        XCTAssertEqual(store.draft, "")
        XCTAssertNil(slot.quote(in: adapter.quoteScope))
        XCTAssertFalse(sent.contains("a1"), "local provenance never travels")
    }

    func testAnOfflineOrBusySendQueuesNothingAndKeepsBothParts() throws {
        // Each is a moment where `send(text:)` would have queued on this phone
        // or the host would have held the message.
        let cases: [(String, (ConversationStore) throws -> Void)] = [
            ("reconnecting", { $0.receive(.state(.reconnecting(attempt: 1))) }),
            ("socket not yet open", { $0.receive(.state(.connecting)) }),
            ("older message waiting", {
                $0.receive(.state(.open))
                $0.queuedMessages = [ConversationQueuedMessage(text: "first")]
            }),
            ("earlier send unsettled", {
                $0.receive(.state(.open))
                $0.operations = [ConversationOperation(id: "op", text: "first", operationEpoch: "e")]
            }),
            ("agent working", {
                $0.receive(.state(.open))
                self.snapshot($0, revision: 2, items: [try self.reply()], state: try self.state("working"))
            }),
            ("host refuses", {
                $0.receive(.state(.open))
                self.snapshot($0, revision: 2, items: [try self.reply()], state: try self.state(send: false))
            }),
        ]
        for (name, setUp) in cases {
            let store = try store()
            let adapter = LatchChatAdapter(store: store)
            var (quote, slot) = try stage(adapter)
            try setUp(store)
            store.draft = Self.question
            let queued = store.queuedMessages
            let operations = store.operations
            let message = ChatOutgoingMessage(text: Self.question, quote: quote)

            XCTAssertEqual(adapter.perform(.send(message), quote: &slot), .refused, name)
            XCTAssertEqual(adapter.perform(.queue(message), quote: &slot), .refused, name)
            XCTAssertFalse(store.canSendDirectly, name)
            XCTAssertEqual(store.queuedMessages, queued, name)
            XCTAssertEqual(store.operations, operations, name)
            XCTAssertEqual(store.draft, Self.question, name)
            XCTAssertEqual(slot.quote(in: adapter.quoteScope), quote, name)
        }
    }

    func testARejectionBeforeTheStoreTakesItKeepsTheDraftAndTheQuote() throws {
        let store = try store()
        store.receive(.state(.open))
        let adapter = LatchChatAdapter(store: store)
        var (quote, slot) = try stage(adapter)
        store.draft = Self.question

        // The question changed after Send was drawn.
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "Older", quote: quote)), quote: &slot), .refused)
        // A quote that is not the staged one.
        let other = ChatQuote(conversationID: "ses", messageID: "a1", text: Self.excerpt)
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: Self.question, quote: other)), quote: &slot), .refused)
        // A slash command, files, and a body over the Hub's limit.
        store.draft = "/compact"
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: "/compact", quote: quote)), quote: &slot), .refused)
        let long = String(repeating: "é", count: 8 * 1024)
        store.draft = long
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: long, quote: quote)), quote: &slot), .refused)
        store.draft = Self.question
        store.addAttachment(ConversationAttachment(name: "a.txt", data: Data(count: 4), kind: .file), maximumBytes: nil)
        let fileIDs = store.attachments.map(\.id.uuidString)
        XCTAssertEqual(
            adapter.perform(.send(ChatOutgoingMessage(text: Self.question, fileIDs: fileIDs, quote: quote)), quote: &slot),
            .refused
        )
        // A screen that keeps no quote cannot send one.
        store.removeAttachment(store.attachments[0].id)
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: Self.question, quote: quote))), .refused)

        XCTAssertEqual(store.draft, Self.question)
        XCTAssertEqual(slot.quote(in: adapter.quoteScope), quote)
        XCTAssertTrue(store.operations.isEmpty && store.queuedMessages.isEmpty)
    }

    func testTheBodyMayReachTheHubLimitButNotPassIt() throws {
        let quote = ChatQuote(conversationID: "ses", messageID: "a1", text: "é")
        let framing = ChatQuoteFormat.body(question: "", excerpt: "é").utf8.count
        for (extra, expected) in [(0, LatchChatIntentOutcome.performed), (1, .refused)] {
            let store = try store()
            store.receive(.state(.open))
            let adapter = LatchChatAdapter(store: store)
            var slot = LatchChatQuoteSlot()
            slot.stage(quote, in: adapter.quoteScope)
            let question = String(repeating: "a", count: 16 * 1024 - framing + extra)
            store.draft = question
            XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: question, quote: quote)), quote: &slot), expected)
            XCTAssertEqual(store.operations.first?.text.utf8.count, expected == .performed ? 16 * 1024 : nil)
        }
    }

    // MARK: - Scope

    func testAQuoteNeverCrossesIntoAnotherSessionGenerationOrStore() throws {
        let first = try store(sessionID: "one")
        let firstAdapter = LatchChatAdapter(store: first)
        var (quote, slot) = try stage(firstAdapter, sessionID: "one")

        // Another session, even with the same generation name.
        let second = try store(sessionID: "two")
        second.receive(.state(.open))
        second.draft = Self.question
        let secondAdapter = LatchChatAdapter(store: second)
        XCTAssertNil(slot.quote(in: secondAdapter.quoteScope))
        XCTAssertEqual(
            secondAdapter.perform(.send(ChatOutgoingMessage(text: Self.question, quote: quote)), quote: &slot), .refused
        )
        XCTAssertTrue(second.operations.isEmpty)
        // A quote selected in one session is never staged in another.
        var other = LatchChatQuoteSlot()
        other.stage(quote, in: secondAdapter.quoteScope)
        XCTAssertNil(other.quote(in: secondAdapter.quoteScope))

        // The same session in a new store, as after pairing again.
        let again = try store(sessionID: "one")
        XCTAssertNil(slot.quote(in: LatchChatAdapter(store: again).quoteScope))

        // The transcript replaced by a new generation; a reconnect keeps it.
        first.receive(.state(.reconnecting(attempt: 1)))
        first.receive(.state(.open))
        XCTAssertEqual(slot.quote(in: firstAdapter.quoteScope), quote)
        snapshot(first, generation: "g2", revision: 1, items: [try reply()], state: try state())
        XCTAssertNil(slot.quote(in: firstAdapter.quoteScope))
        first.draft = Self.question
        XCTAssertEqual(
            firstAdapter.perform(.send(ChatOutgoingMessage(text: Self.question, quote: quote)), quote: &slot), .refused
        )
        XCTAssertTrue(first.operations.isEmpty)
        XCTAssertEqual(first.draft, Self.question)
    }

    // MARK: - Recovery

    func testTheTranscriptShowsOnePlainBodyThroughRecoveryAndEdit() async throws {
        let store = try store()
        let connection = try await connect(store)
        let adapter = LatchChatAdapter(store: store)
        var (quote, slot) = try stage(adapter)
        store.draft = Self.question
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: Self.question, quote: quote)), quote: &slot), .performed)
        let body = ChatQuoteFormat.body(question: Self.question, quote: quote)
        _ = try await sentFrames(connection, count: 1)

        func userTexts() -> [String] {
            store.items.compactMap {
                if case .message("user", let text, _) = $0.kind { return text }
                return nil
            }
        }
        XCTAssertEqual(userTexts(), [body], "the optimistic row is the body")

        // A reconnect replays the unsettled operation by its id, unchanged.
        store.receive(.state(.reconnecting(attempt: 1)))
        store.receive(.state(.open))
        let frames = try await sentFrames(connection, count: 2)
        XCTAssertEqual(frames.compactMap { $0["text"] as? String }, [body, body])
        XCTAssertEqual(Set(frames.compactMap { $0["operationId"] as? String }).count, 1)

        // The host's own row replaces the optimistic one.
        let observed: ConversationItem = try decode("""
        {"id":"u1","ordinal":2,"createdAt":"now","kind":{"type":"message","role":"user",
         "text":\(String(data: try JSONEncoder().encode(body), encoding: .utf8)!),"status":"observed"}}
        """)
        snapshot(store, revision: 2, items: [try reply(), observed], state: try state())
        XCTAssertEqual(userTexts(), [body])
        XCTAssertTrue(store.operations.isEmpty)
        XCTAssertTrue(adapter.snapshot.turns.flatMap { $0.prompt.map { [$0] } ?? [] }.contains { $0.text == body })

        // Edit on a refused send gives the whole body back as plain text.
        // While a newer quote is staged it is refused instead, so the quote
        // is neither lost nor made to frame text nobody asked about.
        store.operations = [ConversationOperation(id: "op", text: body, operationEpoch: "e", status: .refused)]
        let (newer, _) = try stage(adapter)
        slot.stage(newer, in: adapter.quoteScope)
        let row = try XCTUnwrap(adapter.snapshot.operations.first)
        XCTAssertEqual(adapter.perform(.resolveOperation(id: row.id, action: .edit), quote: &slot), .refused)
        XCTAssertEqual(store.draft, "")
        XCTAssertEqual(slot.quote(in: adapter.quoteScope), newer)
        slot.clear()
        XCTAssertEqual(adapter.perform(.resolveOperation(id: row.id, action: .edit), quote: &slot), .performed)
        XCTAssertEqual(store.draft, body)
    }

    // MARK: - Unchanged

    func testAPlainSendIsUnchanged() throws {
        let store = try store()
        store.receive(.state(.reconnecting(attempt: 1)))
        store.draft = "Hello"
        var slot = LatchChatQuoteSlot()
        XCTAssertEqual(LatchChatAdapter(store: store).perform(.queue(ChatOutgoingMessage(text: "Hello")), quote: &slot), .performed)
        XCTAssertEqual(store.queuedMessages.map(\.text), ["Hello"], "a plain message still waits on this phone")
        XCTAssertEqual(store.draft, "")
    }
}

private extension ChatInput {
    var composerState: ChatComposerState? {
        if case .composer(let composer) = self { return composer }
        return nil
    }
}
