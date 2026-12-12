@testable import LatchMobileKit
import XCTest

final class ConversationComposerLayoutTests: XCTestCase {
    private let sendable = ConversationComposerPresentation(canSend: true, notice: nil)
    private let queueable = ConversationComposerPresentation(
        canSend: false, canQueue: true,
        notice: .init(kind: .agentState, title: "Agent working", detail: nil)
    )
    private let blocked = ConversationComposerPresentation(
        canSend: false, canQueue: false,
        notice: .init(kind: .unavailable, title: "Sending unavailable", detail: nil)
    )

    private func layout(
        _ draft: String = "hello",
        _ presentation: ConversationComposerPresentation? = nil,
        files: Int = 0,
        uploading: Bool = false,
        slash: Bool = true,
        canStop: Bool = false,
        dictation: ConversationComposerLayout.Dictation = .notOffered
    ) -> ConversationComposerLayout {
        ConversationComposerLayout(
            draft: draft,
            presentation: presentation ?? sendable,
            stagedFileCount: files,
            isUploading: uploading,
            canUseSlashCommands: slash,
            canStop: canStop,
            dictation: dictation
        )
    }

    func testQueueGlyphOnlyWhenSendingIsOffQueueingIsOnAndNoFilesAreStaged() {
        let queued = layout("later", queueable)
        XCTAssertTrue(queued.queues)
        XCTAssertTrue(queued.canSubmit)
        XCTAssertEqual(queued.sendSymbol, "clock.arrow.circlepath")
        XCTAssertEqual(queued.sendAccessibilityLabel(isUploading: false), "Queue message")

        let withFile = layout("later", queueable, files: 1)
        XCTAssertFalse(withFile.queues, "Files are never queued")
        XCTAssertFalse(withFile.canSubmit, "With a file staged the button waits")
        XCTAssertEqual(withFile.sendSymbol, "arrow.up")

        let live = layout("now", sendable)
        XCTAssertFalse(live.queues, "A send that would go through never shows the queue glyph")
        XCTAssertEqual(live.sendSymbol, "arrow.up")
        XCTAssertEqual(live.sendAccessibilityLabel(isUploading: false), "Send")
        XCTAssertEqual(live.sendAccessibilityLabel(isUploading: true), "Sending attachments")

        let off = layout("nope", blocked)
        XCTAssertFalse(off.queues)
        XCTAssertFalse(off.canSubmit)
    }

    func testStopReplacesSendWhileEmptyAndSitsBesideItOnceThereIsContent() {
        let empty = layout("", canStop: true)
        XCTAssertTrue(empty.showsStop)
        XCTAssertFalse(empty.showsSend, "Stop takes Send's place while the draft is empty")

        let whitespace = layout("  \n", canStop: true)
        XCTAssertFalse(whitespace.showsSend, "Whitespace is not content")

        let drafted = layout("and then", canStop: true)
        XCTAssertTrue(drafted.showsStop)
        XCTAssertTrue(drafted.showsSend, "Send comes back beside Stop once there is content")

        let fileOnly = layout("", files: 1, canStop: true)
        XCTAssertTrue(fileOnly.showsSend, "A staged file is content too")

        let idle = layout("", canStop: false)
        XCTAssertFalse(idle.showsStop)
        XCTAssertTrue(idle.showsSend, "Without a turn to stop, Send always shows")
        XCTAssertFalse(idle.canSubmit, "but an empty draft cannot be sent")
    }

    func testAFileAloneCanBeSentButNotWhileUploading() {
        let fileOnly = layout("", files: 2)
        XCTAssertTrue(fileOnly.hasContent)
        XCTAssertTrue(fileOnly.canSubmit)

        let uploading = layout("", files: 2, uploading: true)
        XCTAssertFalse(uploading.canSubmit)
        XCTAssertFalse(layout("text", uploading: true).canSubmit)
    }

    func testSlashCommandGate() {
        let gated = layout("/compact", sendable, slash: false)
        XCTAssertFalse(gated.canSubmit, "A slash command waits for an idle turn")
        XCTAssertTrue(gated.blocksSlashCommand, "and says so while ordinary sends would go through")

        let leadingSpace = layout("  /compact", sendable, slash: false)
        XCTAssertFalse(leadingSpace.canSubmit, "Leading whitespace does not dodge the gate")

        let allowed = layout("/compact", sendable, slash: true)
        XCTAssertTrue(allowed.canSubmit)
        XCTAssertFalse(allowed.blocksSlashCommand)

        let queuedSlash = layout("/compact", queueable, slash: false)
        XCTAssertFalse(queuedSlash.canSubmit, "A slash command is never queued")
        XCTAssertFalse(queuedSlash.blocksSlashCommand, "The send notice already explains a busy host")

        let midTurn = layout("/compact", .init(canSend: false, canQueue: true, notice: nil), slash: false)
        XCTAssertFalse(midTurn.canSubmit)
        XCTAssertTrue(midTurn.blocksSlashCommand, "A running turn has no send notice, so the gate says so")

        let plain = layout("hello /compact", sendable, slash: false)
        XCTAssertTrue(plain.canSubmit, "Only a leading slash is a command")
        XCTAssertFalse(plain.blocksSlashCommand)
    }

    func testMicShowsWheneverTheBuildOffersDictation() {
        XCTAssertFalse(layout().showsMic, "A build without dictation shows no mic")
        for state: ConversationComposerLayout.Dictation in [.idle, .preparing, .listening, .transcribing, .unavailable] {
            XCTAssertTrue(layout(dictation: state).showsMic, "\(state)")
        }

        let failed = layout(dictation: .unavailable)
        XCTAssertTrue(failed.micIsUnavailable, "A failed attempt reads as unavailable; a tap retries")
        XCTAssertFalse(failed.micIsBusy)
        XCTAssertTrue(failed.canSubmit, "A failed dictation does not hold the draft")

        XCTAssertTrue(layout(dictation: .preparing).micIsBusy)
        XCTAssertTrue(layout(dictation: .transcribing).micIsBusy)
        XCTAssertFalse(layout(dictation: .idle).micIsBusy)
        XCTAssertFalse(layout(dictation: .listening).micIsBusy, "Listening shows the record bar, not a spinner")
    }

    func testRecordBarReplacesTheFooterOnlyWhileListening() {
        let listening = layout("draft so far", canStop: true, dictation: .listening)
        XCTAssertTrue(listening.showsRecordBar)
        XCTAssertFalse(listening.canSubmit, "Send/Queue is hidden with the footer and cannot fire")
        XCTAssertTrue(listening.showsMic, "The mic stays mounted beneath the bar so a held press survives the swap")
        XCTAssertTrue(listening.showsSend, "Send keeps its slot so the mic does not move under a held finger")
        XCTAssertTrue(listening.showsStop, "Stop for the running turn comes back with the footer")

        for state: ConversationComposerLayout.Dictation in [.notOffered, .idle, .preparing, .transcribing, .unavailable] {
            XCTAssertFalse(layout(dictation: state).showsRecordBar, "\(state)")
        }
    }

    func testNothingSendsOrQueuesWhileADictationHoldsTheDraft() {
        for state: ConversationComposerLayout.Dictation in [.preparing, .listening, .transcribing] {
            XCTAssertFalse(layout("ready to go", sendable, dictation: state).canSubmit, "send while \(state)")
            XCTAssertFalse(layout("later", queueable, dictation: state).canSubmit, "queue while \(state)")
            XCTAssertFalse(layout("", files: 1, dictation: state).canSubmit, "file while \(state)")
        }
        let transcribing = layout("ready", sendable, dictation: .transcribing)
        XCTAssertTrue(transcribing.showsSend, "Send stays visible, disabled, while transcribing")
        XCTAssertEqual(transcribing.sendSymbol, "arrow.up")

        XCTAssertTrue(layout("ready", sendable, dictation: .idle).canSubmit, "Idle dictation changes nothing")
        XCTAssertTrue(layout("later", queueable, dictation: .idle).canSubmit)
    }

    func testDictationLeavesTheOtherRulesAlone() {
        let states: [ConversationComposerLayout.Dictation] = [.notOffered, .idle, .unavailable]
        for state in states {
            XCTAssertEqual(layout("", canStop: true, dictation: state).showsSend, false, "Stop still replaces Send (\(state))")
            XCTAssertFalse(layout("/compact", sendable, slash: false, dictation: state).canSubmit, "Slash gate (\(state))")
            XCTAssertFalse(layout("later", queueable, files: 1, dictation: state).queues, "Files never queue (\(state))")
        }
    }
}
