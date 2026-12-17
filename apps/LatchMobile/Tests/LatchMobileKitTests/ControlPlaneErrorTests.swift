import LatchRemoteLinkCore
import XCTest
@testable import LatchMobileKit

final class ControlPlaneErrorTests: XCTestCase {
    private func error(_ status: Int, code: String? = nil, reason: String? = nil) -> ControlPlaneError {
        ControlPlaneError(.http(status: status, path: "/p", code: code, reason: reason))
    }

    func testRefusalsThePhoneCannotRetryAreRejected() {
        for status in [401, 403, 404, 409, 410] {
            XCTAssertEqual(error(status, code: "code", reason: "Why."), .rejected("Why."))
            XCTAssertEqual(error(status, code: "code"), .rejected("code"))
            XCTAssertEqual(error(status), .rejected("The control plane rejected this Remote Link operation."))
        }
    }

    func testEveryOtherFailureKeepsItsKind() {
        XCTAssertEqual(error(500, reason: "Down."), .http(status: 500, path: "/p", reason: "Down."))
        XCTAssertEqual(error(429), .http(status: 429, path: "/p", reason: "request failed"))
        XCTAssertEqual(ControlPlaneError(.transport("down")), .transport("down"))
        XCTAssertEqual(ControlPlaneError(.malformedResponse("bad")), .malformedResponse("bad"))
    }
}
