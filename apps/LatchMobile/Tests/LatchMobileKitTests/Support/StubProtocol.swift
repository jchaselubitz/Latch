import Foundation

@testable import LatchMobileKit

final class StubProtocol: URLProtocol {
    /// Holds a response until the test has applied an intervening state change.
    final class ResponseGate: @unchecked Sendable {
        private let lock = NSLock()
        private var released = false
        private var pending: (() -> Void)?

        fileprivate func respond(_ response: @escaping () -> Void) {
            let sendNow = lock.withLock {
                if released { return true }
                pending = response
                return false
            }
            if sendNow { response() }
        }

        func release() {
            let response = lock.withLock {
                released = true
                let response = pending
                pending = nil
                return response
            }
            response?()
        }
    }

    struct Reply { var status: Int; var body: String }
    private static let lock = NSLock()
    nonisolated(unsafe) private static var replies: [String: Reply] = [:]
    nonisolated(unsafe) private static var seen: [(method: String, path: String, query: String?, headers: [String: String], body: String)] = []

    static func stub(path: String, status: Int = 200, body: String) {
        lock.withLock { replies[path] = Reply(status: status, body: body) }
    }
    static func stub(method: String, path: String, status: Int = 200, body: String) {
        lock.withLock { replies["\(method) \(path)"] = Reply(status: status, body: body) }
    }
    /// Paths whose first `count` requests never complete: the request stays
    /// open until the session is invalidated, like a request cut off by a
    /// stopped loopback adapter.
    nonisolated(unsafe) private static var hangs: [String: Int] = [:]
    static func hang(path: String, count: Int = 1) { lock.withLock { hangs[path] = count } }
    nonisolated(unsafe) private static var gates: [String: ResponseGate] = [:]
    static func holdNextResponse(path: String) -> ResponseGate {
        let gate = ResponseGate()
        lock.withLock { gates[path] = gate }
        return gate
    }
    static func reset() { lock.withLock { replies = [:]; seen = []; hangs = [:]; gates = [:] } }
    static var requests: [(method: String, path: String, query: String?, headers: [String: String], body: String)] {
        lock.withLock { seen }
    }

    /// Path and raw query per request, for assertions about what ended up on
    /// the URL rather than only which route was called.
    static var requestQueries: [(String, String?)] {
        lock.withLock { seen.map { ($0.path, $0.query) } }
    }
    static func session() -> URLSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [StubProtocol.self]
        return URLSession(configuration: configuration)
    }
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let path = request.url?.path ?? ""
        let query = request.url.flatMap {
            URLComponents(url: $0, resolvingAgainstBaseURL: false)?.percentEncodedQuery
        }
        let body = Self.body(of: request)
        Self.lock.withLock {
            Self.seen.append((request.httpMethod ?? "GET", path, query, request.allHTTPHeaderFields ?? [:], String(decoding: body, as: UTF8.self)))
        }
        let method = request.httpMethod ?? "GET"
        let hanging: Bool = Self.lock.withLock {
            guard let remaining = Self.hangs[path], remaining > 0 else { return false }
            Self.hangs[path] = remaining - 1
            return true
        }
        if hanging { return }
        let found = Self.lock.withLock { Self.replies["\(method) \(path)"] ?? Self.replies[path] }
            ?? Reply(status: 404, body: #"{"error":"not found"}"#)
        if let gate = Self.lock.withLock({ Self.gates.removeValue(forKey: path) }) {
            gate.respond { self.respond(found) }
        } else {
            respond(found)
        }
    }

    private func respond(_ found: Reply) {
        let response = HTTPURLResponse(
            url: request.url!, statusCode: found.status, httpVersion: "HTTP/1.1",
            headerFields: ["Content-Type": "application/json"]
        )!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(found.body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}

    private static func body(of request: URLRequest) -> Data {
        if let body = request.httpBody { return body }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var body = Data()
        var buffer = [UInt8](repeating: 0, count: 4_096)
        while stream.hasBytesAvailable {
            let count = stream.read(&buffer, maxLength: buffer.count)
            guard count > 0 else { break }
            body.append(buffer, count: count)
        }
        return body
    }
}
