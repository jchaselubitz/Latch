import ChatCore
import XCTest

@testable import LatchChatAdapter
@testable import LatchMobileKit

/// A reply that is still arriving. ChatKit keeps a reader's place by the
/// message's ID and draws exactly the text it is given, so the adapter must
/// pass both through unchanged across updates, corrections and reconnects.
@MainActor
final class LatchChatStreamingTests: XCTestCase {
    func testEveryUpdateKeepsTheIDAndTheExactText() throws {
        let store = try store(reply: "Keep the original file")
        let texts = [
            "Keep the original file until verification finishes.\n\nA | B",
            "Keep the original file until verification finishes.\n\nA | B\n--- | ---\n1 | 2",
            // CRLF, an open fence, a tab, trailing spaces and a combining mark.
            "Keep the original file.\r\n\r\n```swift\r\n\tlet cafe\u{301} = 1  \r\n",
            // Split between CR and LF.
            "Keep the original file.\r\n\r\n```swift\r\n\tlet cafe\u{301} = 1  \r",
        ]
        for (index, text) in texts.enumerated() {
            try upsert(store, revision: UInt64(index + 2), text: text, status: "partial")
            try assertReply(store, text)
        }
    }

    /// The host's rewrite replaces what was there, even at the same length or
    /// shorter.
    func testACorrectionReplacesTheTextUnderTheSameID() throws {
        let store = try store(reply: "Value is 100. A tail that will go.")
        for (revision, text) in [(2, "Value is 250. A tail that will go."), (3, "Value is 250.")] {
            try upsert(store, revision: UInt64(revision), text: text, status: "complete")
            try assertReply(store, text)
        }
    }

    func testAnOldRevisionNeverBringsBackReplacedText() throws {
        let store = try store(reply: "Draft")
        try upsert(store, revision: 2, text: "Corrected", status: "partial")
        try upsert(store, revision: 2, text: "Draft, delivered late", status: "partial")
        try upsert(store, revision: 1, text: "Draft, delivered later still", status: "partial")
        try assertReply(store, "Corrected")
    }

    /// A reconnect is answered with a snapshot, which replaces the transcript
    /// in place: the same row, once, with the text the host now holds.
    func testTheSnapshotAfterAReconnectKeepsTheRow() throws {
        let store = try store(reply: "Half of the ans")
        store.receive(.failure("The connection was lost."))
        store.receive(.state(.reconnecting(attempt: 1)))
        try assertReply(store, "Half of the ans")

        store.receive(.state(.open))
        store.receive(.message(.snapshot(ConversationSnapshot(
            generation: "g", revision: 9, operationEpoch: "e",
            items: [try item("Half of the answer, and the rest.", status: "complete")],
            state: try idle(), hasMoreBefore: false, reason: "reconnect"
        ))))
        try assertReply(store, "Half of the answer, and the rest.")
    }

    /// Updates that keep arriving closer together than the store's publishing
    /// tick, as a backlog does, must not hold the screen until they stop.
    func testAContinuousStreamIsPublishedWhileItArrives() async throws {
        let store = try store(reply: "0")
        var text = "0"
        var published = Set<String>()
        for revision in 2...80 {
            text += " word"
            store.receive(.message(.itemsUpserted(
                generation: "g", revision: UInt64(revision), items: [try item(text, status: "partial")]
            )))
            try await Task.sleep(for: .milliseconds(2))
            if case .message(_, let shown, _) = store.items.last?.kind { published.insert(shown) }
        }
        XCTAssertGreaterThan(published.count, 2, "only \(published.count) version reached the screen mid-stream")

        // And the last one still arrives.
        try await Task.sleep(for: .milliseconds(100))
        try assertReply(store, text)
    }

    // MARK: - Support

    private func assertReply(
        _ store: ConversationStore, _ text: String, file: StaticString = #filePath, line: UInt = #line
    ) throws {
        let snapshot = LatchChatAdapter(store: store).snapshot
        let messages = snapshot.turns.flatMap(\.entries).compactMap { entry -> ChatMessage? in
            if case .message(let message) = entry { message } else { nil }
        }
        XCTAssertEqual(messages.map(\.id), ["reply"], file: file, line: line)
        // Bytes, not `String` equality, which treats composed forms as equal.
        XCTAssertEqual(messages.first.map { Array($0.text.utf8) }, Array(text.utf8), file: file, line: line)
        XCTAssertNil(messages.first?.delivery, file: file, line: line)
        XCTAssertEqual(snapshot.paging.tailID, "reply", file: file, line: line)
    }

    private func store(reply: String) throws -> ConversationStore {
        let store = ConversationStore(
            sessionID: "ses",
            gateway: LatchGateway(link: try GatewayLink(address: "http://127.0.0.1:8787", token: "")),
            operationRetentionSeconds: 60,
            storage: MemoryConversationStoreStorage()
        )
        store.receive(.message(.snapshot(ConversationSnapshot(
            generation: "g", revision: 1, operationEpoch: "e", items: [try item(reply, status: "partial")],
            state: try idle(), hasMoreBefore: false, reason: nil
        ))))
        return store
    }

    private func upsert(_ store: ConversationStore, revision: UInt64, text: String, status: String) throws {
        store.receive(.message(.itemsUpserted(
            generation: "g", revision: revision, items: [try item(text, status: status)]
        )))
        store.publishPendingChanges()
    }

    private func item(_ text: String, status: String) throws -> ConversationItem {
        try decode([
            "id": "reply", "ordinal": 1, "createdAt": "now",
            "kind": ["type": "message", "role": "assistant", "text": text, "status": status],
        ])
    }

    private func idle() throws -> ConversationState {
        try decode([
            "phase": "idle", "sendMessage": ["enabled": true], "resolveRequest": ["enabled": false],
        ])
    }

    private func decode<T: Decodable>(_ object: [String: Any]) throws -> T {
        try JSONDecoder().decode(T.self, from: JSONSerialization.data(withJSONObject: object))
    }
}
