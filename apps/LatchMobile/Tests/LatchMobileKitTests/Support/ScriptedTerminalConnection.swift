import Foundation

@testable import LatchMobileKit

/// A terminal connection that plays back a script instead of dialling.
///
/// It delivers the scripted frames in order, then either fails at once (when
/// a close code is scripted, or `failsWithoutClosing` is set) or stays open,
/// the way a live attach does between repaints, until it is cancelled or the
/// test calls `drop()` to lose the transport underneath it.
final class ScriptedTerminalConnection: TerminalSocketConnection, @unchecked Sendable {
    enum Dropped: Error { case now }

    private let lock = NSLock()
    private var pending: [TerminalInbound]
    private var sentBinary: [Data] = []
    private var sentText: [String] = []
    private var cancelled = false
    private var dropped = false

    /// Reported the way `URLSessionWebSocketTask` does after the peer closes.
    let closeCode: Int?
    /// Fails the receive loop with no close code at all, which is what a
    /// dropped transport looks like: the peer never sent a close frame.
    let failsWithoutClosing: Bool

    init(frames: [TerminalInbound] = [], closeCode: Int? = nil, failsWithoutClosing: Bool = false) {
        pending = frames
        self.closeCode = closeCode
        self.failsWithoutClosing = failsWithoutClosing
    }

    /// Pane bytes only, as a gateway that announces nothing would send them.
    convenience init(output: [Data], closeCode: Int? = nil, failsWithoutClosing: Bool = false) {
        self.init(
            frames: output.map { TerminalInbound.output($0) },
            closeCode: closeCode,
            failsWithoutClosing: failsWithoutClosing
        )
    }

    /// Announces the held surface with an `attached` control frame carrying
    /// `capability` (none when nil), then sends one pane frame.
    static func announcing(capability: String?, closeCode: Int? = nil) -> ScriptedTerminalConnection {
        var frames: [TerminalInbound] = []
        if let capability {
            frames.append(.control(#"{"type":"attached","resumeCapability":"\#(capability)","resumeWindowSeconds":60}"#))
        }
        frames.append(.output(Data("ready".utf8)))
        return ScriptedTerminalConnection(frames: frames, closeCode: closeCode)
    }

    /// Binary frames sent: PTY input.
    var binary: [Data] { lock.withLock { sentBinary } }
    /// Text frames sent: control messages such as a resize.
    var control: [String] { lock.withLock { sentText } }
    var wasCancelled: Bool { lock.withLock { cancelled } }

    private var isFinished: Bool { lock.withLock { cancelled || dropped } }

    func receive() async throws -> Data {
        switch try await receiveFrame() {
        case .output(let data): return data
        case .control: return Data()
        }
    }

    func receiveFrame() async throws -> TerminalInbound {
        let next: TerminalInbound? = lock.withLock {
            pending.isEmpty ? nil : pending.removeFirst()
        }
        if let next { return next }
        if closeCode != nil || failsWithoutClosing { throw Dropped.now }
        while !isFinished {
            try await Task.sleep(for: .milliseconds(5))
        }
        throw Dropped.now
    }

    func send(_ bytes: Data) async throws {
        lock.withLock { sentBinary.append(bytes) }
    }

    func sendControl(_ text: String) async throws {
        lock.withLock { sentText.append(text) }
    }

    func cancel() {
        lock.withLock { cancelled = true }
    }

    /// Loses the transport without a close frame.
    func drop() {
        lock.withLock { dropped = true }
    }
}
