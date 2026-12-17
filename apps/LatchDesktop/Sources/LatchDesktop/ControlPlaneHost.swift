import CryptoKit
import Foundation
import LatchRemoteLinkCore
import Security

/// Credentials for this Mac at one control-plane deployment.
struct HostEnrollment: Codable, Equatable, Sendable {
    let address: String
    let accountToken: String
    let deviceID: String
    let deviceToken: String
    let publicKey: String
}

protocol HostEnrollmentStoring: Sendable {
    func load() async throws -> HostEnrollment?
    func save(_ enrollment: HostEnrollment) async throws
    func clear() async throws
}

/// Keychain calls block while macOS shows an access prompt (for example for a
/// differently signed build), so they run on one serial queue off the main
/// actor, in the order they were requested.
struct KeychainHostEnrollmentStore: HostEnrollmentStoring {
    private static let queue = DispatchQueue(label: "co.cooperativ.latch.control-plane.keychain")

    private let service: String
    private let account: String

    init(
        service: String = "co.cooperativ.latch.control-plane",
        account: String = "host-enrollment"
    ) {
        self.service = service
        self.account = account
    }

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }

    func load() async throws -> HostEnrollment? { try await perform { try self.read() } }
    func save(_ enrollment: HostEnrollment) async throws { try await perform { try self.write(enrollment) } }
    func clear() async throws { try await perform { try self.delete() } }

    private func perform<T: Sendable>(_ body: @escaping @Sendable () throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            Self.queue.async { continuation.resume(with: Result(catching: body)) }
        }
    }

    private func read() throws -> HostEnrollment? {
        var request = query
        request[kSecReturnData as String] = true
        request[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw ControlPlaneHostError.storage("could not read this Mac's control-plane credentials (\(status))")
        }
        do {
            return try JSONDecoder().decode(HostEnrollment.self, from: data)
        } catch {
            throw ControlPlaneHostError.storage("this Mac's stored control-plane credentials are malformed")
        }
    }

    private func write(_ enrollment: HostEnrollment) throws {
        let data = try JSONEncoder().encode(enrollment)
        SecItemDelete(query as CFDictionary)
        var request = query
        request[kSecValueData as String] = data
        request[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(request as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw ControlPlaneHostError.storage("could not save this Mac's control-plane credentials (\(status))")
        }
    }

    private func delete() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw ControlPlaneHostError.storage("could not remove this Mac's control-plane credentials (\(status))")
        }
    }
}

final class MemoryHostEnrollmentStore: HostEnrollmentStoring, @unchecked Sendable {
    private let lock = NSLock()
    private var enrollment: HostEnrollment?

    init(_ enrollment: HostEnrollment? = nil) { self.enrollment = enrollment }

    func load() throws -> HostEnrollment? {
        lock.lock()
        defer { lock.unlock() }
        return enrollment
    }

    func save(_ enrollment: HostEnrollment) throws {
        lock.lock()
        defer { lock.unlock() }
        self.enrollment = enrollment
    }

    func clear() throws {
        lock.lock()
        defer { lock.unlock() }
        enrollment = nil
    }
}

enum ControlPlaneHostError: LocalizedError, Equatable, Sendable {
    case notConfigured
    case invalidAddress(String)
    case noIdentity
    case http(status: Int, path: String, reason: String)
    case malformedResponse(String)
    case transport(String)
    case storage(String)

    var errorDescription: String? {
        switch self {
        case .notConfigured:
            return "No control plane is set for this Mac. Add its HTTPS address in Remote Access settings."
        case .invalidAddress(let value):
            return "\(value) is not a control-plane address. Use an https:// address."
        case .noIdentity:
            return "This Mac has no remote-access identity yet. Turn remote access on first."
        case .http(let status, let path, let reason):
            return "The control plane refused \(path) (\(status)): \(reason)"
        case .malformedResponse(let detail):
            return "The control plane sent an unexpected response: \(detail)"
        case .transport(let detail), .storage(let detail):
            return detail
        }
    }

    init(_ failure: ControlPlaneFailure) {
        switch failure {
        case .transport(let detail):
            self = .transport(detail)
        case .malformedResponse(let detail):
            self = .malformedResponse(detail)
        case .http(let status, let path, let code, let reason):
            self = .http(status: status, path: path, reason: reason ?? code ?? "request failed")
        }
    }

    var isStaleCredential: Bool {
        guard case .http(let status, _, _) = self else { return false }
        return status == 401 || status == 404
    }
}

/// A helper launch plus the directory identity of the phone it serves.
struct RemoteLinkAssignment: Equatable, Sendable {
    let peerDeviceID: String
    let configuration: RemoteLinkHostConfiguration

    func hasSameAuthority(as other: Self) -> Bool {
        peerDeviceID == other.peerDeviceID
            && configuration.hasSameAuthority(as: other.configuration)
    }
}

/// Relay URL and single-use admission for one WSS socket.
struct RemoteLinkAdmission: Equatable, Sendable {
    let relayURL: String
    let admission: String
}

struct ControlPlaneEnrollment: Decodable, Equatable, Sendable {
    let version: Int
    let enrollmentId: String
    let expiresAt: UInt64
    let relayUrl: String
    let hostPublicKey: String
    let admissionCode: String
    let hostAdmission: String
}

struct ControlPlaneEnrollmentReceipt: Decodable, Equatable, Sendable {
    let version: Int
    let enrollmentId: String
    let hostPublicKey: String
    let controllerPublicKey: String
    let permission: DevicePermission
    let grantRevision: UInt64
    let remoteLinkId: String
}

protocol ControlPlaneHostAPI: Sendable {
    func claimAccount(invitation: String, label: String) async throws -> String
    func enrollHost(accountToken: String, name: String, publicKey: String) async throws -> (deviceID: String, deviceToken: String)
    func rotateHostKey(deviceToken: String, deviceID: String, publicKey: String) async throws
    func openEnrollment(deviceToken: String) async throws -> ControlPlaneEnrollment
    func completeEnrollment(
        deviceToken: String,
        enrollmentID: String,
        controllerPublicKey: String,
        permission: DevicePermission,
        grantRevision: UInt64
    ) async throws -> ControlPlaneEnrollmentReceipt
    func cancelEnrollment(deviceToken: String, enrollmentID: String) async throws
    func setPairingPermission(deviceToken: String, clientDeviceID: String, permission: DevicePermission) async throws
    func revokePairing(deviceToken: String, clientDeviceID: String) async throws
    func remoteLinks(deviceToken: String) async throws -> [RemoteLinkDirectoryEntry]
    func relayAdmission(deviceToken: String, peerDeviceID: String) async throws -> RelayAdmission
    func renewRelayLease(deviceToken: String, leaseID: String) async throws -> RelayLeaseExtension
    /// Asks for one attention alert, optionally carrying a payload sealed to
    /// the phone. Returns whether it was delivered.
    func notifyAttention(deviceToken: String, clientDeviceID: String, eventID: String, sealed: String?, incidentID: String?) async throws -> Bool
    /// Mints the alert-only forwarding credential, replacing any earlier one.
    func mintAttentionCredential(deviceToken: String) async throws -> String
    func revokeAttentionCredential(deviceToken: String) async throws
}

actor HTTPControlPlaneHostAPI: ControlPlaneHostAPI {
    private let transport: ControlPlaneTransport

    init(baseURL: URL, session: URLSession = .shared) {
        transport = ControlPlaneTransport(baseURL: baseURL, session: session)
    }

    func claimAccount(invitation: String, label: String) async throws -> String {
        struct Response: Decodable { let accountToken: String }
        let response: Response = try await send(
            path: "/v1/accounts/claim", method: "POST", token: nil,
            body: ["invitation": invitation, "label": label]
        )
        return response.accountToken
    }

    func enrollHost(accountToken: String, name: String, publicKey: String) async throws -> (deviceID: String, deviceToken: String) {
        struct Response: Decodable { let deviceId: String; let deviceToken: String }
        let response: Response = try await send(
            path: "/v1/devices", method: "POST", token: accountToken,
            body: ["name": name, "platform": "macos", "role": "host", "publicKey": publicKey]
        )
        return (response.deviceId, response.deviceToken)
    }

    func rotateHostKey(deviceToken: String, deviceID: String, publicKey: String) async throws {
        let _: NoContent = try await send(
            path: "/v1/devices/\(ControlPlaneTransport.escape(deviceID))/rotate-key", method: "POST",
            token: deviceToken, body: ["publicKey": publicKey]
        )
    }

    func openEnrollment(deviceToken: String) async throws -> ControlPlaneEnrollment {
        try await send(path: "/v1/enrollments", method: "POST", token: deviceToken, body: [:])
    }

    func completeEnrollment(
        deviceToken: String,
        enrollmentID: String,
        controllerPublicKey: String,
        permission: DevicePermission,
        grantRevision: UInt64
    ) async throws -> ControlPlaneEnrollmentReceipt {
        try await send(
            path: "/v1/enrollments/\(ControlPlaneTransport.escape(enrollmentID))/complete", method: "POST", token: deviceToken,
            body: [
                "controllerPublicKey": controllerPublicKey,
                "permission": permission.rawValue,
                "grantRevision": grantRevision,
            ]
        )
    }

    func cancelEnrollment(deviceToken: String, enrollmentID: String) async throws {
        let _: NoContent = try await send(
            path: "/v1/enrollments/\(ControlPlaneTransport.escape(enrollmentID))", method: "DELETE", token: deviceToken, body: nil
        )
    }

    func setPairingPermission(deviceToken: String, clientDeviceID: String, permission: DevicePermission) async throws {
        let _: NoContent = try await send(
            path: "/v1/pairings", method: "POST", token: deviceToken,
            body: ["clientDeviceId": clientDeviceID, "permission": permission.rawValue]
        )
    }

    func revokePairing(deviceToken: String, clientDeviceID: String) async throws {
        let _: NoContent = try await send(
            path: "/v1/pairings/\(ControlPlaneTransport.escape(clientDeviceID))", method: "DELETE", token: deviceToken, body: nil
        )
    }

    func remoteLinks(deviceToken: String) async throws -> [RemoteLinkDirectoryEntry] {
        struct Response: Decodable { let links: [RemoteLinkDirectoryEntry] }
        let response: Response = try await send(path: "/v1/remote-links", method: "GET", token: deviceToken, body: nil)
        return response.links
    }

    func relayAdmission(deviceToken: String, peerDeviceID: String) async throws -> RelayAdmission {
        try await send(
            path: "/v1/relay-admissions", method: "POST", token: deviceToken,
            body: ["peerDeviceId": peerDeviceID]
        )
    }

    func renewRelayLease(deviceToken: String, leaseID: String) async throws -> RelayLeaseExtension {
        try await send(
            path: "/v1/relay-leases/\(ControlPlaneTransport.escape(leaseID))/renew", method: "POST", token: deviceToken, body: [:]
        )
    }

    func notifyAttention(deviceToken: String, clientDeviceID: String, eventID: String, sealed: String?, incidentID: String?) async throws -> Bool {
        struct Response: Decodable { let delivered: Bool }
        var body: [String: Any] = ["clientDeviceId": clientDeviceID, "eventId": eventID]
        if let sealed { body["sealed"] = sealed }
        if let incidentID { body["incidentId"] = incidentID }
        let response: Response = try await send(
            path: "/v1/attention", method: "POST", token: deviceToken, body: body
        )
        return response.delivered
    }

    func mintAttentionCredential(deviceToken: String) async throws -> String {
        struct Response: Decodable { let version: Int; let scope: String; let token: String }
        let response: Response
        do {
            response = try await send(
                path: "/v1/attention-credentials", method: "POST", token: deviceToken, body: [:]
            )
        } catch ControlPlaneHostError.malformedResponse {
            // A decoding diagnostic must never carry the response onwards.
            throw ControlPlaneHostError.malformedResponse("unreadable alert credential")
        }
        guard response.version == 1, response.scope == "attention",
              ForwardingCredentialFile.isForwardingToken(response.token) else {
            throw ControlPlaneHostError.malformedResponse("unsupported alert credential")
        }
        return response.token
    }

    func revokeAttentionCredential(deviceToken: String) async throws {
        let _: NoContent = try await send(
            path: "/v1/attention-credentials/current", method: "DELETE", token: deviceToken, body: nil
        )
    }

    private func send<Response: Decodable & Sendable>(
        path: String,
        method: String,
        token: String?,
        body: [String: Any]?
    ) async throws -> Response {
        let result: Result<Response, ControlPlaneFailure>
        if let body {
            result = await transport.send(path: path, method: method, token: token, json: body)
        } else {
            result = await transport.send(path: path, method: method, token: token)
        }
        return try result.mapError(ControlPlaneHostError.init).get()
    }
}

@MainActor
final class ControlPlaneHost {
    static let addressKey = "remoteAccessControlPlane"

    private let store: HostEnrollmentStoring
    private let defaults: UserDefaults
    private let apiFactory: @Sendable (URL) -> ControlPlaneHostAPI
    private var ownerInvitation: String?

    /// `nil` leaves the headless forwarder's credential alone entirely.
    private let forwardingFile: ForwardingCredentialFile?
    /// Minting is allowed only while Remote Access is on.
    private var mayMintForwardingCredential = false
    /// Advances whenever the file is invalidated, so a mint that was already
    /// in flight can never write it back.
    private var forwardingGeneration = 0
    /// Mints and revocations run one at a time, in the order requested.
    private var forwardingQueue: Task<Void, Never>?
    private(set) var forwardingCredentialMintedAt: Date?

    init(
        store: HostEnrollmentStoring = KeychainHostEnrollmentStore(),
        defaults: UserDefaults = LatchClient.preferences,
        apiFactory: @escaping @Sendable (URL) -> ControlPlaneHostAPI = { HTTPControlPlaneHostAPI(baseURL: $0) },
        forwardingFile: ForwardingCredentialFile? = nil
    ) {
        self.forwardingFile = forwardingFile
        self.store = store
        self.defaults = defaults
        self.apiFactory = apiFactory
    }

    var address: URL? {
        guard let raw = defaults.string(forKey: Self.addressKey), !raw.isEmpty else { return nil }
        return try? Self.normalize(raw)
    }
    var isConfigured: Bool { address != nil }

    func setOwnerInvitation(_ raw: String) throws {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { ownerInvitation = nil; return }
        guard trimmed.range(of: #"^inv_[0-9a-f]{32}\.[0-9a-f]{64}$"#, options: .regularExpression) != nil else {
            throw ControlPlaneHostError.malformedResponse("owner invitation has an invalid format")
        }
        ownerInvitation = trimmed
    }

    func setAddress(_ raw: String) throws {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { defaults.removeObject(forKey: Self.addressKey); return }
        defaults.set(try Self.normalize(trimmed).absoluteString, forKey: Self.addressKey)
    }

    static func normalize(_ raw: String) throws -> URL {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let candidate = trimmed.contains("://") ? trimmed : "https://\(trimmed)"
        var stripped = candidate
        while stripped.hasSuffix("/") { stripped.removeLast() }
        guard let url = URL(string: stripped),
              ["https", "http"].contains(url.scheme?.lowercased() ?? ""),
              let host = url.host, !host.isEmpty else {
            throw ControlPlaneHostError.invalidAddress(trimmed)
        }
        if url.scheme?.lowercased() == "http" {
            let octets = host.split(separator: ".", omittingEmptySubsequences: false)
            let isIPv4Loopback = octets.count == 4 && octets.first == "127"
                && octets.allSatisfy { UInt8($0) != nil }
            guard host.lowercased() == "localhost" || host == "::1" || isIPv4Loopback else {
                throw ControlPlaneHostError.invalidAddress(trimmed)
            }
        }
        return url
    }

    func enrollment(publicKey: String, name: String) async throws -> HostEnrollment {
        guard let address else { throw ControlPlaneHostError.notConfigured }
        let api = apiFactory(address)
        if let existing = try await store.load(), existing.address == address.absoluteString {
            guard existing.publicKey != publicKey else { return existing }
            do {
                try await api.rotateHostKey(
                    deviceToken: existing.deviceToken, deviceID: existing.deviceID, publicKey: publicKey
                )
            } catch let error as ControlPlaneHostError where error.isStaleCredential {
                invalidateForwardingCredential()
                try await store.clear()
                return try await freshEnrollment(api: api, address: address, publicKey: publicKey, name: name)
            }
            // Rotation revoked the forwarding credential at the control plane.
            invalidateForwardingCredential()
            let rotated = HostEnrollment(
                address: existing.address, accountToken: existing.accountToken,
                deviceID: existing.deviceID, deviceToken: existing.deviceToken, publicKey: publicKey
            )
            try await store.save(rotated)
            await mintAfterEnrollmentChange()
            return rotated
        }
        return try await freshEnrollment(api: api, address: address, publicKey: publicKey, name: name)
    }

    private func freshEnrollment(
        api: ControlPlaneHostAPI,
        address: URL,
        publicKey: String,
        name: String
    ) async throws -> HostEnrollment {
        let label = DeviceName.enrollable(name, policy: .mac, fallback: "Latch Mac")
        guard let invitation = ownerInvitation else {
            throw ControlPlaneHostError.malformedResponse(
                "this Mac needs a one-use owner invitation before its first control-plane enrollment"
            )
        }
        ownerInvitation = nil
        let accountToken = try await api.claimAccount(invitation: invitation, label: label)
        let host = try await api.enrollHost(accountToken: accountToken, name: label, publicKey: publicKey)
        let result = HostEnrollment(
            address: address.absoluteString, accountToken: accountToken,
            deviceID: host.deviceID, deviceToken: host.deviceToken, publicKey: publicKey
        )
        invalidateForwardingCredential()
        try await store.save(result)
        await mintAfterEnrollmentChange()
        return result
    }

    func openRemoteEnrollment(publicKey: String, macName: String) async throws -> RemoteEnrollmentMaterial {
        guard let address else { throw ControlPlaneHostError.notConfigured }
        let api = apiFactory(address)
        var credentials = try await enrollment(publicKey: publicKey, name: macName)
        let opened: ControlPlaneEnrollment
        do {
            opened = try await api.openEnrollment(deviceToken: credentials.deviceToken)
        } catch let error as ControlPlaneHostError where error.isStaleCredential {
            invalidateForwardingCredential()
            try await store.clear()
            credentials = try await enrollment(publicKey: publicKey, name: macName)
            opened = try await api.openEnrollment(deviceToken: credentials.deviceToken)
        }
        guard opened.version == 1, opened.hostPublicKey == publicKey,
              opened.relayUrl.hasPrefix("wss://") else {
            throw ControlPlaneHostError.malformedResponse("enrollment did not preserve this Mac's exact key and secure relay")
        }
        let secret = SymmetricKey(size: .bits256).withUnsafeBytes {
            $0.map { String(format: "%02x", $0) }.joined()
        }
        return RemoteEnrollmentMaterial(
            enrollmentID: opened.enrollmentId, enrollmentSecret: secret,
            hostPublicKey: opened.hostPublicKey, admissionCode: opened.admissionCode,
            hostAdmission: opened.hostAdmission, relayURL: opened.relayUrl,
            expiresAt: opened.expiresAt, controlPlane: address.absoluteString, macName: macName
        )
    }

    func completeRemoteEnrollment(
        enrollmentID: String,
        controllerPublicKey: String,
        permission: DevicePermission,
        grantRevision: UInt64
    ) async throws -> ControlPlaneEnrollmentReceipt {
        let (address, credentials) = try await configuredCredentials()
        let receipt = try await apiFactory(address).completeEnrollment(
            deviceToken: credentials.deviceToken, enrollmentID: enrollmentID,
            controllerPublicKey: controllerPublicKey, permission: permission, grantRevision: grantRevision
        )
        guard receipt.version == 1, receipt.enrollmentId == enrollmentID,
              receipt.hostPublicKey == credentials.publicKey,
              receipt.controllerPublicKey == controllerPublicKey,
              receipt.permission == permission,
              receipt.grantRevision == grantRevision else {
            throw ControlPlaneHostError.malformedResponse("enrollment receipt did not match the locally approved key and grant")
        }
        return receipt
    }

    func cancelRemoteEnrollment(_ enrollmentID: String) async {
        guard let address, let credentials = try? await store.load(),
              credentials.address == address.absoluteString else { return }
        try? await apiFactory(address).cancelEnrollment(
            deviceToken: credentials.deviceToken, enrollmentID: enrollmentID
        )
    }

    func mirrorPermission(clientDeviceID: String, permission: DevicePermission) async throws {
        let (address, credentials) = try await configuredCredentials()
        try await apiFactory(address).setPairingPermission(
            deviceToken: credentials.deviceToken, clientDeviceID: clientDeviceID, permission: permission
        )
    }

    func revokePairing(clientDeviceID: String) async throws {
        let (address, credentials) = try await configuredCredentials()
        try await apiFactory(address).revokePairing(
            deviceToken: credentials.deviceToken, clientDeviceID: clientDeviceID
        )
    }

    /// One helper launch per current pairing, with the peer's directory id so
    /// the helper can be re-admitted after its relay socket closes.
    func remoteLinkAssignments(
        publicKey: String,
        macName: String,
        retaining current: [String: RemoteLinkAssignment] = [:]
    ) async throws -> [RemoteLinkAssignment] {
        guard let address else { throw ControlPlaneHostError.notConfigured }
        let credentials = try await enrollment(publicKey: publicKey, name: macName)
        let api = apiFactory(address)
        let links = try await api.remoteLinks(deviceToken: credentials.deviceToken)
        var assignments: [RemoteLinkAssignment] = []
        for link in links where link.version == 1 && link.grantRevision > 0 {
            if let existing = current[link.peerDeviceId],
               existing.configuration.purpose == "session",
               existing.configuration.peerPublicKey == link.peerPublicKey,
               existing.configuration.grantRevision == link.grantRevision {
                // Its helper already consumed this assignment's admission.
                // Retain the authority identity without minting and then
                // discarding another single-use relay ticket.
                assignments.append(existing)
                continue
            }
            let admission = try await validatedAdmission(
                api: api, deviceToken: credentials.deviceToken, peerDeviceID: link.peerDeviceId
            )
            assignments.append(RemoteLinkAssignment(
                peerDeviceID: link.peerDeviceId,
                configuration: RemoteLinkHostConfiguration(
                    purpose: "session", relayUrl: admission.relayUrl.absoluteString, admission: admission.admission,
                    peerPublicKey: link.peerPublicKey, grantRevision: link.grantRevision
                )
            ))
        }
        return assignments
    }

    /// A fresh single-use admission for a helper whose relay socket ended.
    func freshRelayAdmission(peerDeviceID: String) async throws -> RemoteLinkAdmission {
        let (address, credentials) = try await configuredCredentials()
        let admission = try await validatedAdmission(
            api: apiFactory(address), deviceToken: credentials.deviceToken, peerDeviceID: peerDeviceID
        )
        return RemoteLinkAdmission(relayURL: admission.relayUrl.absoluteString, admission: admission.admission)
    }

    /// Mints one relay admission and refuses any that is not the current
    /// version over WSS, so no caller can launch a helper on an unchecked one.
    private func validatedAdmission(
        api: ControlPlaneHostAPI, deviceToken: String, peerDeviceID: String
    ) async throws -> RelayAdmission {
        let admission = try await api.relayAdmission(deviceToken: deviceToken, peerDeviceID: peerDeviceID)
        guard admission.version == 1, admission.relayUrl.absoluteString.hasPrefix("wss://") else {
            throw ControlPlaneHostError.malformedResponse("unsupported or insecure Remote Link admission")
        }
        return admission
    }

    func notifyAttention(clientDeviceID: String, eventID: String, sealed: String? = nil, incidentID: String? = nil) async throws -> Bool {
        let (address, credentials) = try await configuredCredentials()
        return try await apiFactory(address).notifyAttention(
            deviceToken: credentials.deviceToken, clientDeviceID: clientDeviceID, eventID: eventID, sealed: sealed,
            incidentID: incidentID
        )
    }

    func renewRemoteLinkLease(_ leaseID: String) async throws -> RelayLeaseExtension {
        let (address, credentials) = try await configuredCredentials()
        return try await apiFactory(address).renewRelayLease(
            deviceToken: credentials.deviceToken, leaseID: leaseID
        )
    }

    func forgetEnrollment() async throws {
        // Captured first, so the old credential can still be revoked at the
        // old address without holding up the change that forgot it.
        let previous = try? await store.load()
        discardForwardingCredential(revokingWith: previous)
        try await store.clear()
        invalidateForwardingCredential()
    }

    // MARK: - Alert-only forwarding credential

    var hasForwardingCredentialFile: Bool { forwardingFile?.exists ?? false }

    var hasUsableForwardingCredential: Bool {
        guard let address else { return false }
        return forwardingFile?.isUsable(address: address.absoluteString) ?? false
    }

    var headlessForwarderRejectedCredential: Bool {
        forwardingFile?.headlessRejected(after: forwardingCredentialMintedAt) ?? false
    }

    func allowForwardingCredential(_ allowed: Bool) { mayMintForwardingCredential = allowed }

    /// Mints and writes the credential when the file is not usable, or when
    /// `replacing` says the current one is no longer good. A failure leaves
    /// no file behind.
    func ensureForwardingCredential(replacing: Bool = false) async throws {
        guard let forwardingFile, mayMintForwardingCredential else { return }
        try await enqueueForwarding { [self] in
            guard mayMintForwardingCredential else { return }
            if !replacing, hasUsableForwardingCredential { return }
            try await mintForwardingCredential(into: forwardingFile)
        }.value
    }

    /// Remote Access was turned off: the file goes now, and the credential is
    /// revoked behind it. The returned task ends when the revocation does.
    @discardableResult
    func retireForwardingCredential() -> Task<Void, Never> {
        mayMintForwardingCredential = false
        return discardForwardingCredential(revokingWith: nil)
    }

    private func invalidateForwardingCredential() {
        forwardingGeneration += 1
        forwardingFile?.delete()
    }

    @discardableResult
    private func discardForwardingCredential(revokingWith known: HostEnrollment?) -> Task<Void, Never> {
        guard forwardingFile != nil else { return Task {} }
        invalidateForwardingCredential()
        let revocation = enqueueForwarding { [self] in
            var enrollment = known
            if enrollment == nil { enrollment = try await store.load() }
            guard let enrollment, let url = try? Self.normalize(enrollment.address) else { return }
            // Offline is fine: the file is gone, and revoking the host later
            // invalidates the credential anyway.
            try await apiFactory(url).revokeAttentionCredential(deviceToken: enrollment.deviceToken)
        }
        return Task { _ = await revocation.result }
    }

    private func mintForwardingCredential(into file: ForwardingCredentialFile) async throws {
        let generation = forwardingGeneration
        var minted: (ControlPlaneHostAPI, String)?
        do {
            let (address, credentials) = try await configuredCredentials()
            let api = apiFactory(address)
            let token = try await api.mintAttentionCredential(deviceToken: credentials.deviceToken)
            minted = (api, credentials.deviceToken)
            guard generation == forwardingGeneration, mayMintForwardingCredential else {
                // Whatever is on disk was replaced by this mint.
                file.delete()
                return
            }
            try file.write(address: credentials.address, token: token)
            forwardingCredentialMintedAt = Date()
        } catch {
            guard generation == forwardingGeneration else { return }
            file.delete()
            if let (api, deviceToken) = minted {
                try? await api.revokeAttentionCredential(deviceToken: deviceToken)
            }
            // The host token is invalid or the host was revoked.
            if case .http(401, _, _)? = error as? ControlPlaneHostError { try? await store.clear() }
            throw error
        }
    }

    /// The maintenance loop retries and reports a failure, so enrollment
    /// itself does not fail on it.
    private func mintAfterEnrollmentChange() async {
        try? await ensureForwardingCredential(replacing: true)
    }

    private func enqueueForwarding(
        _ operation: @escaping @MainActor () async throws -> Void
    ) -> Task<Void, Error> {
        let previous = forwardingQueue
        let task = Task { @MainActor in
            await previous?.value
            try await operation()
        }
        forwardingQueue = Task { _ = await task.result }
        return task
    }

    private func configuredCredentials() async throws -> (URL, HostEnrollment) {
        guard let address, let credentials = try await store.load(),
              credentials.address == address.absoluteString else {
            throw ControlPlaneHostError.notConfigured
        }
        return (address, credentials)
    }
}
