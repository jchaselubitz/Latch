import Foundation

@testable import LatchMobileKit

/// A device-owner check with a scripted answer, so the rules around the prompt
/// can be asserted without one.
final class StubDeviceOwnerAuthenticator: DeviceOwnerAuthenticating, @unchecked Sendable {
    private let lock = NSLock()
    private var _available: Bool
    private var _approves: Bool
    private var _failure: Error?
    private var _prompts = 0

    init(available: Bool = true, approves: Bool = true, failure: Error? = nil) {
        _available = available
        _approves = approves
        _failure = failure
    }

    /// How many times the owner was actually asked. The point of the grace
    /// window is that this does not go up on every attach.
    var prompts: Int { lock.withLock { _prompts } }

    func set(approves: Bool) { lock.withLock { _approves = approves } }

    func canAuthenticate() -> Bool { lock.withLock { _available } }

    func authenticate(reason: String) async throws -> Bool {
        let (failure, approves): (Error?, Bool) = lock.withLock {
            _prompts += 1
            return (_failure, _approves)
        }
        if let failure { throw failure }
        return approves
    }
}

/// A clock the test moves by hand, so a grace window can expire without one.
final class MutableClock: @unchecked Sendable {
    private let lock = NSLock()
    private var value = Date(timeIntervalSince1970: 1_700_000_000)

    var now: Date { lock.withLock { value } }

    func advance(_ seconds: TimeInterval) {
        lock.withLock { value = value.addingTimeInterval(seconds) }
    }
}
