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
        try await transport.relayAdmission(peerDeviceId: peerDeviceId, token: accessToken)
            .mapError(ControlPlaneError.init).get()
    }

    public func remoteLinks(accessToken: String) async throws -> [RemoteLinkDirectoryEntry] {
        try await transport.remoteLinks(token: accessToken).mapError(ControlPlaneError.init).get()
    }

    public func renewRelayLease(
        leaseId: String,
        accessToken: String
    ) async throws -> RelayLeaseExtension {
        try await transport.renewRelayLease(leaseId: leaseId, token: accessToken)
            .mapError(ControlPlaneError.init).get()
    }
}
