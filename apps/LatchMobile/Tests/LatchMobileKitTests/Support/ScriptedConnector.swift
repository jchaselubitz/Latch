import Foundation

@testable import LatchMobileKit

/// A scripted link connector: each connect attempt consumes one script entry
/// and either fails with a classified failure or yields a connection the test
/// can drop at will.
final class ScriptedConnector: RemoteLinkConnecting, @unchecked Sendable {
    enum Step {
        case connect(RemotePath)
        case connectWithPermission(RemotePath, DevicePermission)
        case fail(RemoteLinkFailure)
        case failWith(Error)
    }

    final class Connection: RemoteLinkConnection, @unchecked Sendable {
        let path: RemotePath
        let grantRevision: UInt64 = 1
        let permission: DevicePermission
        let timings = RemoteLinkStageTimings(admissionMs: 40, connectMs: 120, peerWaitMs: 5, authenticateMs: 30)
        private let lock = NSLock()
        private var closedFlag = false
        private var waiters: [CheckedContinuation<Void, Never>] = []
        var channels = 0
        var closedByOwner = false

        init(path: RemotePath, permission: DevicePermission = .control) {
            self.path = path
            self.permission = permission
        }

        var isClosed: Bool { lock.withLock { closedFlag } }

        func openGatewayChannel() async throws -> any AuthenticatedGatewayChannel {
            lock.withLock { channels += 1 }
            return NullChannel()
        }

        func waitClosed() async {
            let already: Bool = lock.withLock { closedFlag }
            if already { return }
            await withCheckedContinuation { continuation in
                lock.withLock { waiters.append(continuation) }
            }
        }

        func close() async {
            lock.withLock { closedByOwner = true }
            drop()
        }

        /// Transport loss from outside: the link dies, the owner notices.
        func drop() {
            let pending: [CheckedContinuation<Void, Never>] = lock.withLock {
                closedFlag = true
                let waiters = self.waiters
                self.waiters = []
                return waiters
            }
            pending.forEach { $0.resume() }
        }
    }

    final class NullChannel: AuthenticatedGatewayChannel, @unchecked Sendable {
        func read() async throws -> Data { throw RemoteLinkTransportError.closed }
        func write(_ bytes: Data) async throws {}
        func close() async {}
    }

    private let lock = NSLock()
    private var script: [Step]
    private(set) var attempts = 0
    private(set) var options: [RemoteLinkConnectOptions] = []
    private(set) var connections: [Connection] = []
    /// Resolves each time an attempt starts, so tests can wait for it.
    private var attemptWaiters: [CheckedContinuation<Void, Never>] = []

    init(_ script: [Step]) { self.script = script }

    var latest: Connection? { lock.withLock { connections.last } }

    func connect(record: PairedDeviceRecord, options: RemoteLinkConnectOptions) async throws -> any RemoteLinkConnection {
        let step: Step? = lock.withLock {
            attempts += 1
            self.options.append(options)
            let waiters = attemptWaiters
            attemptWaiters = []
            waiters.forEach { $0.resume() }
            return script.isEmpty ? nil : script.removeFirst()
        }
        switch step {
        case .connect(let path)?:
            let connection = Connection(path: path, permission: record.permission)
            lock.withLock { connections.append(connection) }
            return connection
        case .connectWithPermission(let path, let permission)?:
            let connection = Connection(path: path, permission: permission)
            lock.withLock { connections.append(connection) }
            return connection
        case .fail(let failure)?:
            throw failure
        case .failWith(let error)?:
            throw error
        case nil:
            throw RemoteLinkFailure.transient("script exhausted")
        }
    }

    func nextAttempt() async {
        await withCheckedContinuation { continuation in
            lock.withLock { attemptWaiters.append(continuation) }
        }
    }
}
