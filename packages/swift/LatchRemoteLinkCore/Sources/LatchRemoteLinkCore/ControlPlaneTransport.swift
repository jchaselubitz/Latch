import Foundation

/// Why a control-plane call produced no value, before either app words it.
/// Each app maps this onto its own error type.
public enum ControlPlaneFailure: Error, Equatable, Sendable {
    /// The address could not be used, or the network failed.
    case transport(String)
    /// The answer did not match the contract.
    case malformedResponse(String)
    /// A non-2xx answer. `code` and `reason` are the body's `error` and
    /// `reason` fields exactly as sent, or nil when it had none.
    case http(status: Int, path: String, code: String?, reason: String?)
}

/// The answer of a route that carries nothing: a 204 or an empty body.
public struct NoContent: Decodable, Sendable {
    public init() {}
    public init(from decoder: Decoder) throws {}
}

/// Sends JSON requests to one control-plane deployment.
public struct ControlPlaneTransport: Sendable {
    private let baseURL: URL
    private let session: URLSession

    public init(baseURL: URL, session: URLSession = .shared) {
        self.baseURL = baseURL
        self.session = session
    }

    /// Percent-encodes a value for use inside a request path.
    public static func escape(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? value
    }

    /// Sends a request whose body is a JSON object.
    public func send<Response: Decodable & Sendable>(
        path: String,
        method: String,
        token: String?,
        json: [String: Any]
    ) async -> Result<Response, ControlPlaneFailure> {
        let body: Data
        do {
            body = try JSONSerialization.data(withJSONObject: json)
        } catch {
            return .failure(.malformedResponse(String(describing: error)))
        }
        return await send(path: path, method: method, token: token, body: body)
    }

    /// Sends a request with an already encoded JSON body, or with none.
    public func send<Response: Decodable & Sendable>(
        path: String,
        method: String,
        token: String?,
        body: Data? = nil
    ) async -> Result<Response, ControlPlaneFailure> {
        let address = baseURL.absoluteString + path
        guard let url = URL(string: address) else {
            return .failure(.transport("\(address) is not a usable address"))
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let token {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        if let body {
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }

        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            return .failure(.transport(error.localizedDescription))
        }
        guard let http = response as? HTTPURLResponse else {
            return .failure(.malformedResponse("no HTTP status"))
        }
        guard (200..<300).contains(http.statusCode) else {
            let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
            return .failure(.http(
                status: http.statusCode,
                path: path,
                code: object?["error"] as? String,
                reason: object?["reason"] as? String
            ))
        }
        if data.isEmpty, let empty = NoContent() as? Response { return .success(empty) }
        do {
            return .success(try JSONDecoder().decode(Response.self, from: data))
        } catch {
            return .failure(.malformedResponse(String(describing: error)))
        }
    }
}
