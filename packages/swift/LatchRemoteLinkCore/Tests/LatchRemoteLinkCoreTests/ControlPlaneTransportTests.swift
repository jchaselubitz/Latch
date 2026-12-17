import LatchRemoteLinkCore
import XCTest

private final class StubProtocol: URLProtocol {
    nonisolated(unsafe) static var status = 200
    nonisolated(unsafe) static var body = Data()
    nonisolated(unsafe) static var networkError: URLError?
    nonisolated(unsafe) static var request: URLRequest?
    nonisolated(unsafe) static var sentBody: Data?

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        Self.request = request
        Self.sentBody = request.httpBodyStream.map(Self.read)
        if let error = Self.networkError {
            client?.urlProtocol(self, didFailWithError: error)
            return
        }
        let response = HTTPURLResponse(
            url: request.url!, statusCode: Self.status, httpVersion: nil, headerFields: nil
        )!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Self.body)
        client?.urlProtocolDidFinishLoading(self)
    }

    private static func read(_ stream: InputStream) -> Data {
        stream.open()
        defer { stream.close() }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 1024)
        while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 {
            data.append(buffer, count: count)
        }
        return data
    }
}

final class ControlPlaneTransportTests: XCTestCase {
    private struct Answer: Decodable, Equatable { let value: Int }
    private var transport: ControlPlaneTransport!

    override func setUp() {
        StubProtocol.status = 200
        StubProtocol.body = Data()
        StubProtocol.networkError = nil
        StubProtocol.request = nil
        StubProtocol.sentBody = nil
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [StubProtocol.self]
        transport = ControlPlaneTransport(
            baseURL: URL(string: "https://control.example/base")!,
            session: URLSession(configuration: configuration)
        )
    }

    func testAJSONRequestCarriesTheTokenAndBody() async throws {
        StubProtocol.body = Data(#"{"value":3}"#.utf8)
        let result: Result<Answer, ControlPlaneFailure> = await transport.send(
            path: "/v1/things/\(ControlPlaneTransport.escape("a b?c"))", method: "POST",
            token: "secret", json: ["key": "value"]
        )
        XCTAssertEqual(result, .success(Answer(value: 3)))
        let request = try XCTUnwrap(StubProtocol.request)
        XCTAssertEqual(request.url?.absoluteString, "https://control.example/base/v1/things/a%20b%3Fc")
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Accept"), "application/json")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer secret")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertEqual(StubProtocol.sentBody, Data(#"{"key":"value"}"#.utf8))
    }

    func testARequestWithoutABodyOrTokenSendsNeitherHeader() async throws {
        let result: Result<NoContent, ControlPlaneFailure> = await transport.send(
            path: "/v1/things", method: "DELETE", token: nil
        )
        guard case .success = result else { return XCTFail("an empty body is a NoContent: \(result)") }
        let request = try XCTUnwrap(StubProtocol.request)
        XCTAssertNil(request.value(forHTTPHeaderField: "Authorization"))
        XCTAssertNil(request.value(forHTTPHeaderField: "Content-Type"))
        XCTAssertNil(StubProtocol.sentBody)
    }

    private func failure() async -> ControlPlaneFailure? {
        let result: Result<Answer, ControlPlaneFailure> = await transport.send(path: "/p", method: "GET", token: nil)
        guard case .failure(let failure) = result else { return nil }
        return failure
    }

    func testARefusalKeepsTheCodeAndReasonApart() async {
        StubProtocol.status = 409
        StubProtocol.body = Data(#"{"error":"taken","reason":"Already used."}"#.utf8)
        var refusal = await failure()
        XCTAssertEqual(refusal, .http(status: 409, path: "/p", code: "taken", reason: "Already used."))

        StubProtocol.body = Data("<html>".utf8)
        refusal = await failure()
        XCTAssertEqual(refusal, .http(status: 409, path: "/p", code: nil, reason: nil))
    }

    func testAnUnreadableAnswerAndANetworkErrorAreDistinct() async {
        StubProtocol.body = Data(#"{"other":1}"#.utf8)
        guard case .malformedResponse = await failure() else { return XCTFail("expected a malformed answer") }

        StubProtocol.networkError = URLError(.notConnectedToInternet)
        guard case .transport = await failure() else { return XCTFail("expected a transport failure") }
    }
}
