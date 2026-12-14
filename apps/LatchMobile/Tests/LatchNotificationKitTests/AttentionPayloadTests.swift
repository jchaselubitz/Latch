import CryptoKit
import Foundation
import XCTest
@testable import LatchNotificationKit

final class AttentionPayloadTests: XCTestCase {
    /// The vector in `crates/latch/src/cli/serve/attention/seal.rs`
    /// (`interop`): sealed by the Rust `hpke` crate on the Mac side.
    let secret = "896615161d5c4dab6be99bb69b180f22c86eb0ac1b8912e958ed5dd08813573b"
    let event = "0123456789abcdef0123456789abcdef"
    let wire = "5395375bbdd01f8bf21bdef04680cbec79f3a2f8b3c110e5d0b3186636666c448553f9cf22c79b1b6ab25b15835e5f5256bacc499ec9f868201ccbdceea3c8f61a11422f256646f245c9acb01acb68787147a91ac93d9058e19acb2071a7acdbf93308d752a83beea3bea4abd7f8d548e758c16f473d3176e61a7541985ac6"

    /// `interop::INCIDENT_WIRE`: an incident alert, same key and event.
    let incidentWire = "7239545aa568996c8c6a364f1e08c4cbec8b54bd576a8c8e94627c49a6820a1aaa7e72e5ec7f798561fdaf69b6fed18abce1de05c74e5bd7d71823145beb5435115da3735c1b8fd2abe67f86cda6ce6c9b5901e45853cb31c2e2645943898abaf0914184d00a03d91c0cfaafab2258b127cddbfda95bd980aaa1da2bb7604ddf933dc8d9a3bf29670be33e1ffe07dcceb144798cd043dba64a5faddde0603071d0c86fd2a5265daefb94623eb412dfda7626761e780755bc41491979df5a95c4004504ca09bb2dd788ac38"

    private var key: Curve25519.KeyAgreement.PrivateKey {
        try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: Data(hex: secret)!)
    }

    func testRichRequestNotificationUsesSealedClassification() throws {
        let raw = Data(#"{"v":1,"s":"session","n":"Agent session","k":"approval","r":"app_access","a":"Safari"}"#.utf8)
        let payload = try JSONDecoder().decode(AttentionPayload.self, from: raw)
        XCTAssertEqual(AttentionNotification(payload).body, "Wants to use Safari")
        let plan = AttentionPayload(sessionID: "session", name: "Agent session", title: nil,
                                    kind: .approval, requestKind: "plan_approval")
        XCTAssertEqual(AttentionNotification(plan).body, "Plan ready for approval")
    }

    func testCodexRequestKindsUseSpecificNotificationCopy() {
        for (kind, expected) in [
            ("browser", "Browser access requested"),
            ("permissions", "Additional permissions requested"),
            ("question", "Has a question"),
            ("elicitation_form", "Information requested"),
            ("elicitation_url", "Action requested")
        ] {
            let payload = AttentionPayload(sessionID: "session", name: "Codex", title: nil,
                                           kind: .approval, requestKind: kind)
            XCTAssertEqual(AttentionNotification(payload).body, expected)
        }
    }

    func testOpensWhatTheMacSealed() throws {
        let payload = try AttentionPayload.open(sealedHex: wire, eventID: event, privateKey: key)
        XCTAssertEqual(payload, AttentionPayload(sessionID: "ses_vector", name: "auth-refactor", title: "Refactor auth", kind: .approval))
    }

    func testRefusesAnotherEventAnotherKeyOrTampering() {
        XCTAssertThrowsError(try AttentionPayload.open(sealedHex: wire, eventID: String(repeating: "f", count: 32), privateKey: key))
        XCTAssertThrowsError(try AttentionPayload.open(sealedHex: wire, eventID: event, privateKey: .init()))
        var tampered = Array(wire)
        tampered[tampered.count - 1] = tampered.last == "0" ? "1" : "0"
        XCTAssertThrowsError(try AttentionPayload.open(sealedHex: String(tampered), eventID: event, privateKey: key))
        XCTAssertThrowsError(try AttentionPayload.open(sealedHex: "zz", eventID: event, privateKey: key))
    }

    func testWordsAndRoutingComeFromThePayload() {
        let approval = AttentionNotification(AttentionPayload(sessionID: "ses_1", name: "auth", title: "  ", kind: .approval))
        XCTAssertEqual(approval.title, "auth", "a blank title falls back to the name")
        XCTAssertEqual(approval.body, "Needs your input")
        XCTAssertEqual(approval.threadIdentifier, "latch-session-ses_1")
        let done = AttentionNotification(AttentionPayload(sessionID: "ses_2", name: "n", title: "Refactor auth", kind: .completion))
        XCTAssertEqual(done.title, "Refactor auth")
        XCTAssertEqual(done.body, "Finished working")
        let background = AttentionNotification(AttentionPayload(sessionID: "ses_3", name: "n", title: nil, kind: .completion, backgroundTasks: 2))
        XCTAssertEqual(background.body, "Turn finished · 2 background tasks still running")
        let one = AttentionNotification(AttentionPayload(sessionID: "ses_3", name: "n", title: nil, kind: .completion, backgroundTasks: 1))
        XCTAssertEqual(one.body, "Turn finished · 1 background task still running")
    }

    func testDecodesTheBackgroundCountAndToleratesItsAbsence() throws {
        let json = Data(#"{"v":1,"s":"ses_1","n":"n","k":"completion","b":3}"#.utf8)
        XCTAssertEqual(try JSONDecoder().decode(AttentionPayload.self, from: json).backgroundTasks, 3)
        let plain = Data(#"{"v":1,"s":"ses_1","n":"n","k":"completion"}"#.utf8)
        XCTAssertNil(try JSONDecoder().decode(AttentionPayload.self, from: plain).backgroundTasks)
    }

    func testFindsSealedFieldsOnlyInTheExpectedShape() {
        let userInfo: [AnyHashable: Any] = ["aps": [:], "latch": ["e": event, "c": wire]]
        XCTAssertEqual(AttentionNotification.sealedFields(in: userInfo)?.eventID, event)
        XCTAssertNil(AttentionNotification.sealedFields(in: ["latch": ["e": "nothex", "c": wire]]))
        XCTAssertNil(AttentionNotification.sealedFields(in: ["aps": [:]]))
        XCTAssertEqual(AttentionNotification.sessionID(in: [AttentionNotification.sessionIDKey: "ses_1"]), "ses_1")
    }

    func testOpensAnIncidentAlertTheMacSealed() throws {
        let payload = try AttentionPayload.open(sealedHex: incidentWire, eventID: event, privateKey: key)
        XCTAssertEqual(payload, AttentionPayload(
            sessionID: "ses_vector", name: "auth-refactor", title: "Refactor auth", kind: .approval,
            incidentID: "inc_0123456789abcdef0123456789abcdef", category: "needs_input", expiresAt: 1_800_000_600
        ))
        let notification = AttentionNotification(payload)
        XCTAssertEqual(notification.title, "Refactor auth")
        XCTAssertEqual(notification.body, "Needs your input")
        XCTAssertEqual(notification.sessionID, "ses_vector")
        XCTAssertEqual(notification.incidentID, "inc_0123456789abcdef0123456789abcdef")
    }

    /// What the phones shipped before incident alerts did with one: version
    /// 1, kind `approval`, the extra keys ignored. The same bytes must still
    /// decode with nothing but the old fields.
    func testAnIncidentAlertStillReadsAsAVersion1Approval() throws {
        let raw = Data(#"{"v":1,"s":"ses_1","n":"n","k":"approval","i":"inc_1","c":"rate_limited","x":5}"#.utf8)
        let payload = try JSONDecoder().decode(AttentionPayload.self, from: raw)
        XCTAssertEqual(payload.kind, .approval)
        XCTAssertEqual(payload.sessionID, "ses_1")
        XCTAssertEqual(payload.category, "rate_limited")
        let version2 = Data(#"{"v":2,"s":"ses_1","n":"n","k":"approval","i":"inc_1","c":"needs_input"}"#.utf8)
        XCTAssertEqual(try JSONDecoder().decode(AttentionPayload.self, from: version2).incidentID, "inc_1")
        let version3 = Data(#"{"v":3,"s":"ses_1","n":"n","k":"approval"}"#.utf8)
        XCTAssertThrowsError(try JSONDecoder().decode(AttentionPayload.self, from: version3))
    }

    func testIncidentWordingComesFromTheCategoryAndStaysGeneric() {
        for (category, expected) in [
            ("needs_input", "Needs your input"),
            ("sign_in_required", "Sign-in required"),
            ("connection_problem", "Connection problem"),
            ("rate_limited", "Rate limited"),
            ("agent_stopped", "Agent stopped"),
            ("possibly_stalled", "May be stalled"),
            ("something_new", "Needs attention")
        ] {
            let payload = AttentionPayload(sessionID: "ses_1", name: "n", title: nil, kind: .approval,
                                           requestKind: "command", incidentID: "inc_1", category: category)
            XCTAssertEqual(AttentionNotification(payload).body, expected)
        }
    }

    func testAnAlertPastItsExpiryIsStale() {
        let payload = AttentionPayload(sessionID: "ses_1", name: "n", title: nil, kind: .approval,
                                       incidentID: "inc_1", category: "needs_input", expiresAt: 100)
        XCTAssertFalse(payload.isExpired(now: 99))
        XCTAssertTrue(payload.isExpired(now: 100))
        let legacy = AttentionPayload(sessionID: "ses_1", name: "n", title: nil, kind: .completion)
        XCTAssertFalse(legacy.isExpired(now: .max), "a transition alert carries no expiry")
        XCTAssertFalse(AttentionNotification.expiredBody.contains("ses_"))
    }

    func testFindsTheIncidentIDTheExtensionAdded() {
        let userInfo: [AnyHashable: Any] = [
            AttentionNotification.sessionIDKey: "ses_1",
            AttentionNotification.incidentIDKey: "inc_1"
        ]
        XCTAssertEqual(AttentionNotification.sessionID(in: userInfo), "ses_1")
        XCTAssertEqual(AttentionNotification.incidentID(in: userInfo), "inc_1")
        XCTAssertNil(AttentionNotification.incidentID(in: [AttentionNotification.sessionIDKey: "ses_1"]))
    }

    /// The extension's whole path for each payload version: find the sealed
    /// fields, open them with this phone's key, and take the routing ids.
    func testSealedIncidentAlertsOfBothVersionsReachTheirSessionAndIncident() throws {
        let recipient = Curve25519.KeyAgreement.PrivateKey()
        for version in [1, 2] {
            let plaintext = Data(#"{"v":\#(version),"s":"ses_1","n":"n","k":"approval","i":"inc_1","c":"needs_input","x":9999999999}"#.utf8)
            var sender = try HPKE.Sender(
                recipientKey: recipient.publicKey,
                ciphersuite: .Curve25519_SHA256_ChachaPoly,
                info: AttentionPayload.info
            )
            let sealed = try sender.seal(plaintext, authenticating: Data(event.utf8))
            let userInfo: [AnyHashable: Any] = [
                "latch": ["e": event, "c": (sender.encapsulatedKey + sealed).lowercaseHex]
            ]

            let fields = try XCTUnwrap(AttentionNotification.sealedFields(in: userInfo))
            let payload = try AttentionPayload.open(sealedHex: fields.sealed, eventID: fields.eventID, privateKey: recipient)
            let notification = AttentionNotification(payload)

            XCTAssertEqual(notification.sessionID, "ses_1", "version \(version)")
            XCTAssertEqual(notification.incidentID, "inc_1", "version \(version)")
            XCTAssertEqual(notification.body, "Needs your input", "version \(version)")
            XCTAssertFalse(payload.isExpired(now: 1_800_000_000))
        }
    }

    func testKeyIsCreatedOnceAndReused() {
        final class Box: @unchecked Sendable { var data: Data? }
        let box = Box()
        let store = NotificationKeyStore(storage: .init(read: { box.data }, write: { box.data = $0; return true }))
        XCTAssertNil(store.load())
        let first = store.loadOrCreate()
        XCTAssertNotNil(first)
        XCTAssertEqual(store.loadOrCreate()?.rawRepresentation, first?.rawRepresentation)
        XCTAssertEqual(NotificationKeyStore.publicKeyHex(first!).count, 64)

        let refusing = NotificationKeyStore(storage: .init(read: { nil }, write: { _ in false }))
        XCTAssertNil(refusing.loadOrCreate(), "a key that could not be stored must not be registered")
    }
}
