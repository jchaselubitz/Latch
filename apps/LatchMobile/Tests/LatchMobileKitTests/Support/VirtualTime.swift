import Foundation

@testable import LatchMobileKit

/// A controllable clock and sleeper so backoff is asserted, not waited for.
final class VirtualTime: @unchecked Sendable {
    private let lock = NSLock()
    private var now = Date(timeIntervalSince1970: 1_800_000_000)
    private(set) var sleeps: [Duration] = []
    private var sleepers: [(Duration, CheckedContinuation<Void, Error>)] = []

    var date: Date { lock.withLock { now } }

    func clock() -> Date { date }

    func sleep(_ duration: Duration) async throws {
        try await withCheckedThrowingContinuation { continuation in
            lock.withLock {
                sleeps.append(duration)
                sleepers.append((duration, continuation))
            }
        }
    }

    /// Advances time and wakes every sleeper that has waited long enough.
    func advance(by seconds: TimeInterval) {
        let woken: [CheckedContinuation<Void, Error>] = lock.withLock {
            now = now.addingTimeInterval(seconds)
            let due = sleepers.filter { Self.seconds($0.0) <= seconds }
            sleepers.removeAll { Self.seconds($0.0) <= seconds }
            return due.map(\.1)
        }
        woken.forEach { $0.resume() }
    }

    /// Wakes the earliest sleeper regardless of duration.
    func wakeAll() {
        let woken: [CheckedContinuation<Void, Error>] = lock.withLock {
            let all = sleepers.map(\.1)
            sleepers = []
            return all
        }
        woken.forEach { $0.resume() }
    }

    static func seconds(_ duration: Duration) -> TimeInterval {
        Double(duration.components.seconds) + Double(duration.components.attoseconds) / 1e18
    }
}
