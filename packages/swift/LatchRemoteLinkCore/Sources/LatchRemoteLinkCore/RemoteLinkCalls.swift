import Foundation

/// The device-authenticated Remote Link routes both apps call. Each app keeps
/// a thin wrapper that maps `ControlPlaneFailure` onto its own error type.
extension ControlPlaneTransport {
    /// Asks for a single-use admission to the relay session shared with
    /// `peerDeviceId`.
    public func relayAdmission(
        peerDeviceId: String,
        token: String
    ) async -> Result<RelayAdmission, ControlPlaneFailure> {
        await send(
            path: "/v1/relay-admissions",
            method: "POST",
            token: token,
            json: ["peerDeviceId": peerDeviceId]
        )
    }

    /// The authenticated peer links the control plane currently projects.
    public func remoteLinks(token: String) async -> Result<[RemoteLinkDirectoryEntry], ControlPlaneFailure> {
        let result: Result<RemoteLinkDirectory, ControlPlaneFailure> = await send(
            path: "/v1/remote-links",
            method: "GET",
            token: token
        )
        return result.map(\.links)
    }

    /// Extends an already redeemed relay lease.
    public func renewRelayLease(
        leaseId: String,
        token: String
    ) async -> Result<RelayLeaseExtension, ControlPlaneFailure> {
        await send(
            path: "/v1/relay-leases/\(Self.escape(leaseId))/renew",
            method: "POST",
            token: token,
            json: [:]
        )
    }
}

/// The body of `GET /v1/remote-links`.
private struct RemoteLinkDirectory: Decodable, Sendable {
    let links: [RemoteLinkDirectoryEntry]
}
