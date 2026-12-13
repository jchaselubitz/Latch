import ChatCore
import XCTest

@testable import LatchChatAdapter
@testable import LatchMobileKit

/// The store's conversation as ChatKit receives it. Grouping and ordering are
/// covered by `ConversationProjectionTests`; these check what the adapter
/// adds: that nothing is lost or renamed, and that answers find their way back.
@MainActor
final class LatchChatAdapterTests: XCTestCase {
    private func store(_ items: [ConversationItem], state: ConversationState) throws -> ConversationStore {
        let store = ConversationStore(
            sessionID: "ses",
            gateway: LatchGateway(link: try GatewayLink(address: "http://127.0.0.1:8787", token: "")),
            operationRetentionSeconds: 60,
            storage: MemoryConversationStoreStorage()
        )
        store.receive(.message(.snapshot(ConversationSnapshot(
            generation: "g", revision: 1, operationEpoch: "e", items: items,
            state: state, hasMoreBefore: false, reason: nil
        ))))
        return store
    }

    private func decode<T: Decodable>(_ json: String) throws -> T {
        try JSONDecoder().decode(T.self, from: Data(json.utf8))
    }

    private func pending(_ requestID: String) throws -> ConversationState {
        try decode("""
        {"phase":"awaiting_input","sendMessage":{"enabled":false},"resolveRequest":{"enabled":true},
         "pendingRequest":"\(requestID)"}
        """)
    }

    private func request(_ fields: String) throws -> ConversationItem {
        try decode("""
        {"id":"r","ordinal":1,"createdAt":"now","kind":{"type":"request","requestId":"req",
         "requestType":"permission","prompt":"Continue?","status":"pending",\(fields)}}
        """)
    }

    // MARK: - Fixtures

    func testEveryFixtureBecomesASnapshotThatKeepsEveryItem() throws {
        let idle: ConversationState = try decode(
            #"{"phase":"idle","sendMessage":{"enabled":true},"resolveRequest":{"enabled":false}}"#
        )
        var conversations: [(name: String, items: [ConversationItem], state: ConversationState)] = []
        let cases = Self.repository.appendingPathComponent("fixtures/conversation/claude/cases")
        for directory in try FileManager.default.contentsOfDirectory(at: cases, includingPropertiesForKeys: nil)
        where directory.hasDirectoryPath {
            struct Expected: Decodable { let snapshot: ConversationSnapshot }
            let data = try Data(contentsOf: directory.appendingPathComponent("expected.json"))
            let snapshot = try JSONDecoder().decode(Expected.self, from: data).snapshot
            conversations.append((directory.lastPathComponent, snapshot.items, snapshot.state))
        }
        let preview = try JSONDecoder().decode(PreviewFile.self, from: Data(contentsOf: Self.repository
            .appendingPathComponent("apps/LatchMobile/App/LatchMobile/Conversation/PreviewConversations.json")))
        let standard = preview.conversations.standard
        conversations += [
            ("preview ready", standard, idle),
            ("preview envelopes", preview.conversations.envelopes, idle),
            ("preview working", standard + preview.working.appended, idle),
            ("preview request", standard + preview.awaitingInput.appended, try pending(preview.awaitingInput.pendingRequest)),
        ]
        XCTAssertGreaterThan(conversations.count, 4)

        for (name, items, state) in conversations {
            let adapter = LatchChatAdapter(store: try store(items, state: state))
            let snapshot = adapter.snapshot
            XCTAssertEqual(snapshot, adapter.snapshot, name)
            XCTAssertEqual(snapshot.paging.tailID, items.last?.id, name)
            XCTAssertEqual(snapshot.pendingRequest?.requestID, state.pendingRequest, name)
            for item in items { XCTAssertNotNil(snapshot.rowID(containing: item.id), "\(name) lost \(item.id)") }
            let rows = snapshot.turns.flatMap { ($0.prompt.map { [$0.id] } ?? []) + $0.entries.map(\.id) }
            XCTAssertEqual(Set(rows).count, rows.count, "\(name) repeats a row identifier")
        }
    }

    private struct PreviewFile: Decodable {
        struct Conversations: Decodable { let standard, envelopes: [ConversationItem] }
        struct Working: Decodable { let appended: [ConversationItem] }
        struct Awaiting: Decodable {
            let appended: [ConversationItem]
            let pendingRequest: String
        }

        let conversations: Conversations
        let working: Working
        let awaitingInput: Awaiting
    }

    // MARK: - Agent events

    func testActivitiesAreFlattenedAndNestWithAnUnknownSibling() throws {
        let items: [ConversationItem] = try decode("""
        [{"id":"agent","ordinal":1,"createdAt":"now","kind":{"type":"subagent","subagentId":"a",
          "agentType":"Explore","status":"running","summary":"Reading"}},
         {"id":"tasks","ordinal":2,"createdAt":"now","parentSubagentId":"agent","kind":{"type":"task_list",
          "tasks":[{"id":"t","title":"Review","status":"in_progress"}]}},
         {"id":"notice","ordinal":3,"createdAt":"now","kind":{"type":"notice","noticeKind":"rate_limit","text":"Slow"}},
         {"id":"edit","ordinal":4,"createdAt":"now","kind":{"type":"file_change","path":"a.swift","diffSummary":"+ test"}},
         {"id":"unknown","ordinal":5,"createdAt":"now","kind":{"type":"future_activity"}}]
        """)
        let state: ConversationState = try decode(
            #"{"phase":"working","sendMessage":{"enabled":false},"resolveRequest":{"enabled":false}}"#
        )
        let snapshot = LatchChatAdapter(store: try store(items, state: state), host: LatchChatHost(appName: "Example")).snapshot
        XCTAssertEqual(snapshot.turns.first?.entries, [
            .event(ChatAgentEvent(
                id: "agent",
                content: .subagent(ChatSubagent(
                    name: "Explore", progress: ChatProgress(.running, label: "Running"), summary: "Reading"
                )),
                children: [ChatAgentEvent(id: "tasks", content: .checklist(ChatChecklist(title: "Tasks", steps: [
                    ChatChecklist.Step(id: "t", title: "Review", progress: ChatProgress(.running, label: "In Progress")),
                ])))]
            )),
            .event(ChatAgentEvent(
                id: "notice", content: .notice(ChatAgentNotice(kind: .problem, label: "Rate Limit", text: "Slow"))
            )),
            .event(ChatAgentEvent(id: "edit", content: .fileChange(ChatFileChange(path: "a.swift", diff: "+ test")))),
            .placeholder(ChatPlaceholder(id: "unknown", text: "This item needs a newer version of Example to display.")),
        ])
        XCTAssertEqual(snapshot.rowID(containing: "tasks"), "agent")
    }

    // MARK: - Requests

    func testFormIsFlattenedAndItsAnswersReturnAsWireValues() throws {
        let item = try request("""
        "choices":[],"requestKind":"elicitation_form",
        "options":[{"id":"submit_form","label":"Submit"},{"id":"cancel","label":"Cancel"}],
        "details":{"schema":{"type":"object","required":["count"],"properties":{
          "count":{"type":"integer","minimum":1,"maximum":9},
          "level":{"type":"integer","enum":[10,20],"default":20},
          "on":{"type":"boolean"}}}}
        """)
        let snapshot = LatchChatAdapter(store: try store([item], state: pending("req"))).snapshot
        let request = try XCTUnwrap(snapshot.pendingRequest)
        let form = try XCTUnwrap(request.form)
        XCTAssertEqual(form.fields.map(\.id), ["count", "level", "on"])
        XCTAssertEqual(form.fields[1].defaultValue, .option(id: "1"))

        let submit = try XCTUnwrap(request.options.first { $0.needs == .form })
        var draft = ChatFormDraft()
        draft.set(.text("12"), for: form.fields[0])
        XCTAssertNil(request.answer(choosing: submit, form: draft))
        draft.set(.text("3"), for: form.fields[0])
        draft.set(.boolean(false), for: form.fields[2])
        let answer = try XCTUnwrap(request.answer(choosing: submit, form: draft))
        let presentation = try XCTUnwrap(
            ConversationProjection.project(items: [item], state: pending("req")).pendingRequest
        )
        XCTAssertEqual(
            ChatRequestMapping(request: presentation).resolution(for: answer.content),
            .option(id: "submit_form", text: nil, form: [
                "count": .integer(3), "level": .integer(20), "on": .boolean(false),
            ])
        )
    }

    func testAFormThatCannotBeExpressedSaysSoAndKeepsItsOtherOptions() throws {
        let item = try request("""
        "choices":[],"requestKind":"elicitation_form",
        "options":[{"id":"submit_form","label":"Submit"},{"id":"cancel","label":"Cancel"}],
        "details":{"schema":{"type":"object","properties":{"tags":{"type":"array"}}}}
        """)
        let request = try XCTUnwrap(LatchChatAdapter(store: try store([item], state: pending("req"))).snapshot.pendingRequest)
        XCTAssertNil(request.form)
        XCTAssertEqual(request.fallback, "Complete this form at the terminal.")
        XCTAssertNil(request.answer(choosing: request.options[0]))
        XCTAssertNotNil(request.answer(choosing: request.options[1]))
    }

    func testAnswersReachTheStoreOnceAndOnlyForTheRequestTheyName() throws {
        let item = try request(#""choices":["Yes","No"]"#)
        let store = try store([item], state: pending("req"))
        let adapter = LatchChatAdapter(store: store)
        let request = try XCTUnwrap(adapter.snapshot.pendingRequest)
        let answer = try XCTUnwrap(request.answer(choosing: request.options[0]))

        XCTAssertEqual(adapter.perform(.answer(ChatRequestAnswer(requestID: "older", content: answer.content))), .refused)
        XCTAssertEqual(adapter.perform(.answer(answer)), .performed)
        XCTAssertEqual(store.resolveAttempts.map(\.choice), ["Yes"])
        XCTAssertEqual(adapter.perform(.answer(answer)), .refused)
        XCTAssertEqual(adapter.snapshot.pendingRequest?.answer?.outcome, .submitting)
    }

    private func update(_ store: ConversationStore, _ items: [ConversationItem], _ state: ConversationState) {
        store.receive(.message(.snapshot(ConversationSnapshot(
            generation: "g", revision: 2, operationEpoch: "e", items: items,
            state: state, hasMoreBefore: false, reason: nil
        ))))
    }

    func testRequestsSettledElsewhereGiveBackTheExactDraftAndSendNothing() throws {
        let idle: ConversationState = try decode(
            #"{"phase":"idle","sendMessage":{"enabled":true},"resolveRequest":{"enabled":false}}"#
        )
        func item(_ id: String, _ ordinal: Int, _ status: String) throws -> ConversationItem {
            try decode("""
            {"id":"\(id)","ordinal":\(ordinal),"createdAt":"now","kind":{"type":"request","requestId":"\(id)",
             "requestType":"permission","prompt":"Continue?","status":"\(status)","choices":["Yes","No"]}}
            """)
        }
        let store = try store([], state: idle)
        store.receive(.state(.open))
        store.draft = "  Half a thought\n"
        store.addAttachment(ConversationAttachment(name: "a.txt", data: Data(count: 4), kind: .file), maximumBytes: nil)
        let adapter = LatchChatAdapter(store: store)
        let before = adapter.snapshot.footer

        update(store, [try item("one", 1, "pending")], try pending("one"))
        guard case .request(let first) = adapter.snapshot.footer else { return XCTFail("the request takes the composer's place") }
        let late = try XCTUnwrap(first.answer(choosing: first.options[0]))
        XCTAssertEqual(adapter.perform(.send(ChatOutgoingMessage(text: store.draft))), .refused)

        // Answered at the terminal; another takes its place at once.
        update(store, [try item("one", 1, "resolved"), try item("two", 2, "pending")], try pending("two"))
        XCTAssertEqual(adapter.snapshot.pendingRequest?.requestID, "two")
        XCTAssertEqual(adapter.perform(.answer(late)), .refused, "an answer to the first never reaches the second")

        update(store, [try item("one", 1, "resolved"), try item("two", 2, "resolved")], idle)
        XCTAssertEqual(adapter.snapshot.footer, before)
        XCTAssertEqual(store.draft, "  Half a thought\n")
        XCTAssertEqual(adapter.perform(.answer(late)), .refused)
        XCTAssertTrue(store.resolveAttempts.isEmpty)
        XCTAssertTrue(store.operations.isEmpty && store.waitingMessages.isEmpty)
    }

    // MARK: - Writing

    func testTheComposerQueuesAndSteersWhenTheHostHoldsMessages() throws {
        let store = try store([], state: decode("""
        {"phase":"working","sendMessage":{"enabled":true},"resolveRequest":{"enabled":false},
         "withdrawMessage":{"enabled":true},"steerTurnId":"turn-1"}
        """))
        store.receive(.state(.open))
        let adapter = LatchChatAdapter(store: store)
        func layout() throws -> ChatComposerLayout {
            let snapshot = adapter.snapshot
            guard case .composer(let composer) = snapshot.footer else { throw CocoaError(.coderInvalidValue) }
            return ChatComposerLayout(draft: "hello", composer: composer, turn: snapshot.turnControls)
        }
        XCTAssertEqual(adapter.snapshot.turnControls.turnID, "turn-1")
        XCTAssertTrue(try layout().queues)
        XCTAssertTrue(try layout().canSteer)
        store.addAttachment(ConversationAttachment(name: "a.txt", data: Data(count: 4), kind: .file), maximumBytes: nil)
        XCTAssertTrue(try layout().canSubmit)
        XCTAssertFalse(try layout().canSteer, "files cannot be steered")
    }

    func testALateSendIsRefusedRatherThanQueued() throws {
        let working: ConversationState = try decode(
            #"{"phase":"working","sendMessage":{"enabled":false},"resolveRequest":{"enabled":false}}"#
        )
        let store = try store([], state: working)
        store.draft = "Next"
        let adapter = LatchChatAdapter(store: store)
        let message = ChatOutgoingMessage(text: "Next")

        XCTAssertEqual(adapter.perform(.send(message)), .refused)
        XCTAssertEqual(store.draft, "Next")
        XCTAssertEqual(adapter.perform(.queue(message)), .performed)
        XCTAssertEqual(store.draft, "")
        XCTAssertEqual(adapter.snapshot.waiting.map(\.text), ["Next"])

        let reader = LatchChatAdapter(store: store, host: LatchChatHost(
            readOnly: ChatNotice(id: "read-only", kind: .readOnly, title: "Read only")
        ))
        XCTAssertEqual(reader.perform(.removeWaiting(messageID: adapter.snapshot.waiting[0].id)), .refused)
        XCTAssertEqual(store.waitingMessages.count, 1)
    }

    private static let repository = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().deletingLastPathComponent()
}
