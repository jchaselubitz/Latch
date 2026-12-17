import Foundation
import LatchRemoteLinkCore

// Defined in LatchRemoteLinkCore, which the desktop app shares. The aliases let
// an app that imports only this kit keep naming them.
public typealias RelayAdmission = LatchRemoteLinkCore.RelayAdmission
public typealias RemoteLinkDirectoryEntry = LatchRemoteLinkCore.RemoteLinkDirectoryEntry
public typealias RelayLeaseExtension = LatchRemoteLinkCore.RelayLeaseExtension

/// Device-authenticated Remote Link control-plane operations.
public protocol SignalingClient: Sendable {
    func relayAdmission(peerDeviceId: String, accessToken: String) async throws -> RelayAdmission
    func remoteLinks(accessToken: String) async throws -> [RemoteLinkDirectoryEntry]
    func renewRelayLease(leaseId: String, accessToken: String) async throws -> RelayLeaseExtension
}

extension SignalingClient {
    public func relayAdmission(for record: PairedDeviceRecord) async throws -> RelayAdmission {
        try await relayAdmission(
            peerDeviceId: record.signalingMacDeviceId(),
            accessToken: record.signalingAccessToken()
        )
    }
}

extension HTTPControlPlaneClient {
    public func relayAdmission(
        peerDeviceId: String,
        accessToken: String
    ) async throws -> RelayAdmission {
        try await sendRemoteLink(
            path: "/v1/relay-admissions",
            method: "POST",
            json: ["peerDeviceId": peerDeviceId],
            accessToken: accessToken
        )
    }

    public func remoteLinks(accessToken: String) async throws -> [RemoteLinkDirectoryEntry] {
        struct Response: Decodable { let links: [RemoteLinkDirectoryEntry] }
        let response: Response = try await request(
            path: "/v1/remote-links",
            method: "GET",
            body: nil,
            accessToken: accessToken
        )
        return response.links
    }

    public func renewRelayLease(
        leaseId: String,
        accessToken: String
    ) async throws -> RelayLeaseExtension {
        try await sendRemoteLink(
            path: "/v1/relay-leases/\(ControlPlaneTransport.escape(leaseId))/renew",
            method: "POST",
            json: [:],
            accessToken: accessToken
        )
    }

    private func sendRemoteLink<T: Decodable & Sendable>(
        path: String,
        method: String,
        json: [String: Any],
        accessToken: String
    ) async throws -> T {
        let result: Result<T, ControlPlaneFailure> = await transport.send(
            path: path, method: method, token: accessToken, json: json
        )
        return try result.mapError(ControlPlaneError.init).get()
    }
}
