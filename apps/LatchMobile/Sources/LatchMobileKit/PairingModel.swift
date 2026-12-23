import Foundation
import LatchNotificationKit
import LatchRemoteLinkCore
import Observation

#if canImport(AVFoundation)
import AVFoundation
#endif

/// Whether the app may use the camera, which is the one iOS permission the
/// pairing screen depends on.
///
/// This is modeled rather than read inline so the screen can say what is wrong
/// and what to do about it: a first-run prompt, a trip to Settings, and a
/// device without a usable camera are three different dead ends.
public enum CameraPermission: Equatable, Sendable {
    case notDetermined
    case authorized
    case denied
    case restricted
    /// No camera at all — the simulator, mostly.
    case unavailable

    public var explanation: String? {
        switch self {
        case .authorized, .notDetermined:
            return nil
        case .denied:
            return """
            Latch needs the camera to read the pairing code on your Mac. \
            Turn it on in Settings › Latch › Camera, or paste the Remote Link code.
            """
        case .restricted:
            return """
            Camera access is restricted on this phone, so the code cannot be scanned. \
            Paste the Remote Link code instead.
            """
        case .unavailable:
            return "This device has no camera. Paste the Remote Link code instead."
        }
    }
}

/// The camera authorization calls, behind a protocol so the pairing flow is
/// testable without a camera or a permission prompt.
public protocol CameraAuthorizing: Sendable {
    func current() -> CameraPermission
    func request() async -> CameraPermission
}

/// The real thing.
public struct SystemCameraAuthorization: CameraAuthorizing {
    public init() {}

    public func current() -> CameraPermission {
        #if canImport(AVFoundation)
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: return .authorized
        case .denied: return .denied
        case .restricted: return .restricted
        case .notDetermined: return .notDetermined
        @unknown default: return .denied
        }
        #else
        return .unavailable
        #endif
    }

    public func request() async -> CameraPermission {
        #if canImport(AVFoundation)
        guard current() == .notDetermined else { return current() }
        _ = await AVCaptureDevice.requestAccess(for: .video)
        return current()
        #else
        return .unavailable
        #endif
    }
}

/// A camera permission fixed at construction, for tests and previews.
public struct StubCameraAuthorization: CameraAuthorizing {
    private let permission: CameraPermission

    public init(_ permission: CameraPermission) {
        self.permission = permission
    }

    public func current() -> CameraPermission { permission }
    public func request() async -> CameraPermission { permission }
}

/// A validated Remote Link enrollment code.
public struct PairingProposal: Equatable, Sendable {
    public let payload: PairingPayload
    /// This phone's identity, as it will be enrolled.
    public let devicePublicKey: String

    /// The Mac as the confirmation screen should name it.
    public var macDisplayName: String {
        if !payload.macName.isEmpty { return payload.macName }
        return "Mac \(HexCoding.abbreviate(payload.hostPublicKey))"
    }

    public var macFingerprint: String {
        HexCoding.abbreviate(payload.hostPublicKey)
    }
}

/// Prepared native enrollment. The comparison is derived only after the WSS
/// carrier and Noise XX transcript exist. The durable record arrives only
/// after the Mac's explicit approval and encrypted receipt.
public protocol RemoteEnrollmentSession: Sendable {
    var comparison: String { get }
    func awaitApprovedRecord() async throws -> PairedDeviceRecord
    func close() async
}

public protocol RemoteEnrollmentProviding: Sendable {
    func prepare(
        payload: PairingPayload,
        deviceName: String,
        permission: DevicePermission
    ) async throws -> any RemoteEnrollmentSession
}

public struct UnavailableRemoteEnrollmentProvider: RemoteEnrollmentProviding {
    public init() {}
    public func prepare(
        payload: PairingPayload,
        deviceName: String,
        permission: DevicePermission
    ) async throws -> any RemoteEnrollmentSession {
        throw ControlPlaneError.rejected("This build does not include the native Remote Link enrollment provider.")
    }
}

/// Where pairing is.
public enum PairingState: Equatable, Sendable {
    /// No pairing, and none in progress.
    case idle
    /// The camera is live and no code has been accepted yet.
    case scanning
    /// A code validated. Connecting creates the authenticated comparison.
    case confirming(PairingProposal)
    /// Noise authenticated; compare this transcript-derived code on the Mac.
    case comparing(PairingProposal, String)
    /// Completing encrypted enrollment.
    case enrolling
    /// Paired and usable.
    case paired(PairedDeviceRecord)
    /// Paired once, then revoked. The record is kept so the app can say so.
    case revoked(PairedDeviceRecord)
    /// The attempt failed. The message is already user-facing.
    case failed(String)
}

/// The pairing flow: identity, scan, enroll, confirm, persist, revoke.
///
/// Every step that can fail resolves to a `PairingState` with a sentence in
/// it, because the whole screen is a security decision the person has to be
/// able to read. Nothing here logs the pairing secret.
@MainActor
@Observable
public final class PairingModel {
    public private(set) var state: PairingState = .idle
    public private(set) var cameraPermission: CameraPermission = .notDetermined
    /// The identity the next pairing enrolls, created on first use. A model
    /// that keeps one pairing has one identity, and this is it.
    public private(set) var identity: DeviceIdentity?
    private var collection = PairedDeviceCollection()
    /// Every saved pairing, in the order they were made.
    public var records: [PairedDeviceRecord] { collection.records }
    /// The pairing in use, when there is one.
    public var record: PairedDeviceRecord? { collection.selected }
    /// Set while a control-plane call is in flight.
    public private(set) var isBusy = false

    /// What this phone asks to be called on the Mac's device list.
    public var deviceName: String
    private let identityStore: DeviceIdentityStoring
    /// Set when this model keeps several pairings, each with its own identity.
    private let identityRing: (any DeviceIdentityRing)?
    private let devices: any PairedDeviceCollectionStoring
    /// Whether `collection` reflects the store. Nothing is written until it
    /// does: saving over pairings that could not be read would lose them.
    private var hasLoaded = false
    private let notificationKeys: NotificationKeyRing?
    private let camera: CameraAuthorizing
    private let clientFactory: @Sendable (URL) -> ControlPlaneClient
    private let enrollmentProvider: any RemoteEnrollmentProviding
    private var enrollmentSession: (any RemoteEnrollmentSession)?
    /// The last string the scanner handed over, so the same code re-read many
    /// times a second does not restart the flow or flash an error repeatedly.
    private var lastScanned: String?

    /// Keeps one pairing. For an app that holds one model per Mac.
    public init(
        identityStore: DeviceIdentityStoring = KeychainDeviceIdentityStore(),
        deviceStore: PairedDeviceStoring = KeychainPairedDeviceStore(),
        camera: CameraAuthorizing = SystemCameraAuthorization(),
        deviceName: String = "",
        enrollmentProvider: any RemoteEnrollmentProviding = UnavailableRemoteEnrollmentProvider(),
        clientFactory: @escaping @Sendable (URL) -> ControlPlaneClient = { HTTPControlPlaneClient(baseURL: $0) }
    ) {
        self.identityStore = identityStore
        self.identityRing = nil
        self.devices = SinglePairedDeviceCollectionStore(store: deviceStore)
        self.notificationKeys = nil
        self.camera = camera
        self.deviceName = deviceName
        self.enrollmentProvider = enrollmentProvider
        self.clientFactory = clientFactory
    }

    /// Keeps a pairing with each of several Macs, one of them in use.
    /// `enrollmentProvider` and the link connector must read the same
    /// `identities`. `notificationKeys` is told when a Mac is unpaired, so its
    /// alerts can no longer be opened.
    public init(
        identities: any DeviceIdentityRing,
        devices: any PairedDeviceCollectionStoring,
        notificationKeys: NotificationKeyRing? = nil,
        camera: CameraAuthorizing = SystemCameraAuthorization(),
        deviceName: String = "",
        enrollmentProvider: any RemoteEnrollmentProviding = UnavailableRemoteEnrollmentProvider(),
        clientFactory: @escaping @Sendable (URL) -> ControlPlaneClient = { HTTPControlPlaneClient(baseURL: $0) }
    ) {
        self.identityStore = identities
        self.identityRing = identities
        self.devices = devices
        self.notificationKeys = notificationKeys
        self.camera = camera
        self.deviceName = deviceName
        self.enrollmentProvider = enrollmentProvider
        self.clientFactory = clientFactory
    }

    /// Whether another Mac can be paired now.
    public var canAddPairing: Bool { identityRing != nil || record == nil }

    /// The phone's own name, which is what a person expects to recognize in
    /// the Mac's device list.
    public static var defaultDeviceName: String {
        #if canImport(UIKit) && !os(macOS)
        return UIDeviceName.current
        #else
        return "iPhone"
        #endif
    }

    /// Loads the saved pairings and this phone's identity at launch.
    public func restore() async {
        cameraPermission = camera.current()
        if deviceName.isEmpty { deviceName = Self.defaultDeviceName }
        // Read first: a pairing interrupted before its identity was filed is
        // finished by `prepareIdentity`.
        let loaded = (try? loadCollection()) != nil
        do {
            try prepareIdentity()
        } catch {
            state = .failed(Self.describe(error))
            return
        }
        guard loaded else { return }
        // An upgraded phone's one notification key belongs to the one Mac it
        // was registered with. Said now, before a second Mac can be paired.
        if records.count == 1, let only = records.first {
            notificationKeys?.adoptSharedKey(forMac: only.mac.publicKey)
        }
        if record != nil { settle() }
    }

    private func loadCollection() throws {
        collection = try devices.load()
        hasLoaded = true
    }

    /// Files the identities of finished pairings and makes the next one.
    private func prepareIdentity() throws {
        if let identityRing {
            for record in records { try identityRing.claim(publicKey: record.devicePublicKey) }
        }
        identity = try identityStore.loadOrCreate()
    }

    /// Saves first and publishes after, so the screen never shows a pairing
    /// that did not reach the keychain.
    private func persist(_ change: (inout PairedDeviceCollection) -> Void) throws {
        if !hasLoaded { try loadCollection() }
        var next = collection
        change(&next)
        try devices.save(next)
        collection = next
    }

    /// Whether the person is in the middle of pairing.
    private var isPairing: Bool {
        switch state {
        case .scanning, .confirming, .comparing, .enrolling: return true
        case .idle, .paired, .revoked, .failed: return false
        }
    }

    /// Shows the pairing in use, unless that would end a pairing in progress.
    private func settle() {
        guard !isPairing else { return }
        state = restingState
    }

    private var restingState: PairingState {
        guard let record else { return .idle }
        return record.revoked ? .revoked(record) : .paired(record)
    }

    private static func describe(_ error: Error) -> String {
        (error as? DeviceIdentityError)?.message
            ?? (error as? ControlPlaneError)?.message
            ?? error.localizedDescription
    }

    // MARK: - Choosing a Mac

    /// Makes the pairing with that Mac the one in use, and returns it.
    @discardableResult
    public func select(_ macPublicKey: String) -> PairedDeviceRecord? {
        guard let chosen = collection[macPublicKey] else { return nil }
        guard chosen != record else { return chosen }
        // A choice that could not be saved still holds until the app closes.
        do { try persist { $0.select(macPublicKey) } } catch { collection.select(macPublicKey) }
        settle()
        return chosen
    }

    // MARK: - Scanning

    /// Opens the scanner, asking for the camera if this is the first time.
    public func beginScanning() async {
        guard canAddPairing else { return }
        if identityRing != nil {
            do {
                if !hasLoaded { try loadCollection() }
                try prepareIdentity()
            } catch {
                state = .failed(Self.describe(error))
                return
            }
        }
        lastScanned = nil
        cameraPermission = camera.current()
        if cameraPermission == .notDetermined {
            cameraPermission = await camera.request()
        }
        state = .scanning
    }

    /// Leaves the flow without pairing.
    public func cancel() {
        if let enrollmentSession {
            Task { await enrollmentSession.close() }
        }
        enrollmentSession = nil
        lastScanned = nil
        state = restingState
    }

    /// Handles one string from the scanner or the manual-entry field.
    ///
    /// The scanner delivers the same code repeatedly, so a string identical to
    /// the last one is dropped: without that, a code that fails validation
    /// would re-report its failure many times a second.
    public func scanned(_ value: String, now: Date = Date()) {
        // A scan is only meaningful while a pairing can be added, and only
        // while the flow is waiting for one. A repeat during confirmation must not
        // restart the screen the person is in the middle of reading.
        guard canAddPairing else { return }
        switch state {
        case .idle, .scanning, .failed:
            break
        case .confirming, .comparing, .enrolling, .paired, .revoked:
            return
        }
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed != lastScanned else { return }
        lastScanned = trimmed
        guard let identity else {
            state = .failed("This phone has no device identity yet.")
            return
        }
        do {
            let payload = try PairingPayload.parse(trimmed, now: now)
            state = .confirming(
                PairingProposal(
                    payload: payload,
                    devicePublicKey: identity.publicKey
                )
            )
        } catch let error as PairingPayloadError {
            state = .failed(error.message)
        } catch {
            state = .failed(error.localizedDescription)
        }
    }

    // MARK: - Enrolling

    /// Opens the native WSS/Noise enrollment link.
    ///
    /// Expiry is rechecked here rather than trusted from the scan.
    public func confirm(now: Date = Date()) async {
        guard case .confirming(let proposal) = state else { return }
        guard identity != nil else {
            state = .failed("This phone has no device identity yet.")
            return
        }
        do {
            try proposal.payload.checkLifetime(now: now)
        } catch let error as PairingPayloadError {
            state = .failed(error.message)
            return
        } catch {
            state = .failed(error.localizedDescription)
            return
        }

        state = .enrolling
        isBusy = true
        defer { isBusy = false }
        do {
            let session = try await enrollmentProvider.prepare(
                payload: proposal.payload,
                deviceName: Self.enrollableName(deviceName),
                permission: .control
            )
            enrollmentSession = session
            state = .comparing(proposal, session.comparison)
        } catch let error as ControlPlaneError {
            state = .failed(error.message)
        } catch let error as DeviceIdentityError {
            state = .failed(error.message)
        } catch {
            state = .failed(error.localizedDescription)
        }
    }

    /// Continues only after the person confirms the transcript code matches
    /// the Mac. Persistence happens after the encrypted receipt and current
    /// directory grant both verify in the native provider.
    public func confirmComparison() async {
        guard case .comparing = state, let enrollmentSession else { return }
        state = .enrolling
        isBusy = true
        defer { isBusy = false }
        do {
            let record = try await enrollmentSession.awaitApprovedRecord()
            let replaced = collection[record.mac.publicKey]
            try persist {
                $0.save(record)
                $0.select(record.mac.publicKey)
            }
            self.enrollmentSession = nil
            state = restingState
            // The record is saved. An identity that could not be filed is
            // still found where it is, and filed on the next launch.
            try? prepareIdentity()
            if let replaced, replaced.deviceId != record.deviceId { await retire(replaced) }
        } catch let error as ControlPlaneError {
            state = .failed(error.message)
        } catch let error as DeviceIdentityError {
            state = .failed(error.message)
        } catch {
            state = .failed(error.localizedDescription)
        }
    }

    /// This phone's name, reduced to what the control plane will accept.
    static func enrollableName(_ raw: String) -> String {
        DeviceName.enrollable(raw, policy: .phone, fallback: defaultDeviceName)
    }

    // MARK: - Permission state and revocation

    /// Re-reads the device record from the control plane.
    ///
    /// This is how the phone learns that the Mac revoked it or changed what it
    /// may do. It is called when the pairing screen appears and when the app
    /// returns to the foreground, in the same spirit as re-running gateway
    /// discovery: state that was decided elsewhere is not assumed to hold.
    public func refreshPermission() async {
        guard let record else { return }
        await refreshPermission(of: record)
    }

    /// Re-reads every pairing, for the screen that lists them.
    public func refreshAllPermissions() async {
        for record in records { await refreshPermission(of: record) }
    }

    private func refreshPermission(of saved: PairedDeviceRecord) async {
        guard let token = saved.accessToken else { return }
        isBusy = true
        defer { isBusy = false }
        do {
            let confirmation = try await clientFactory(saved.controlPlane)
                .device(deviceId: saved.deviceId, accessToken: token)
            if confirmation.device.revoked {
                // A server-confirmed revoke is terminal. Use the same path as
                // an invalidated credential so the now-useless token is
                // removed instead of being persisted with the revoked record.
                markRevoked(saved)
                return
            }
            // The pairing may have been removed or made again meanwhile.
            guard var updated = current(saved),
                  updated.permission != confirmation.device.permission else { return }
            updated.permission = confirmation.device.permission
            try persist { $0.save(updated) }
            settle()
        } catch let error as ControlPlaneError {
            switch error {
            case .rejected:
                // The control plane no longer recognizes this device or its
                // token. That is a revocation from the phone's point of view,
                // and saying so is more honest than leaving a paired screen
                // that cannot work.
                markRevoked(saved)
            default:
                break
            }
        } catch {
            // A refresh is advisory. A network failure must not make a working
            // pairing look revoked.
        }
    }

    // MARK: - Attention notifications

    /// The opaque APNs token iOS handed the app, hex encoded, kept so it can be
    /// registered as soon as a pairing exists and re-registered if it changes.
    public private(set) var pushToken: String?
    /// The pairings whose control plane holds this phone's token, by the
    /// device id each knows the phone as.
    private var pushRegistrations: Set<String> = []
    /// Whether every active pairing's control plane holds this phone's token.
    public var pushRegistered: Bool {
        let active = records.filter(\.isActive)
        return !active.isEmpty && active.allSatisfy { pushRegistrations.contains($0.deviceId) }
    }

    /// iOS delivered (or refreshed) the device token. Registration needs a
    /// paired device credential; before one exists the token is only kept.
    public func pushTokenReceived(_ token: Data) async {
        let hex = HexCoding.encode(token)
        guard hex != pushToken || !pushRegistered else { return }
        pushToken = hex
        pushRegistrations = []
        await registerPushIfPossible()
    }

    /// Registers the retained token with each paired device credential, so
    /// every paired Mac can alert this phone and not only the one in use. Best
    /// effort: a failure leaves `pushRegistered` false and the next foreground
    /// tries again. Nothing else is sent.
    public func registerPushIfPossible() async {
        guard let pushToken else { return }
        for saved in records where saved.isActive && !pushRegistrations.contains(saved.deviceId) {
            guard let token = saved.accessToken else { continue }
            do {
                try await clientFactory(saved.controlPlane).registerPush(token: pushToken, accessToken: token)
            } catch {
                continue
            }
            if self.pushToken == pushToken, current(saved) != nil { pushRegistrations.insert(saved.deviceId) }
        }
    }

    /// Revokes this phone's pairing with one Mac, from this phone: the one
    /// named, or the one in use.
    ///
    /// The local record and the device identity go unconditionally: if the
    /// control plane cannot be reached, the phone must still stop being able
    /// to connect. The Mac's own revoke stays authoritative for the
    /// server-side half. Pairings with other Macs are not affected.
    public func revoke(_ macPublicKey: String? = nil) async {
        guard let saved = pairing(macPublicKey) else { return }
        isBusy = true
        defer { isBusy = false }
        await tellControlPlaneRevoked(saved)
        guard current(saved) != nil else { return }
        forget(saved.mac.publicKey)
    }

    /// Drops one pairing and the identity it was made with: the one named, or
    /// the one in use.
    public func forget(_ macPublicKey: String? = nil) {
        lastScanned = nil
        if let saved = pairing(macPublicKey) {
            let macKey = saved.mac.publicKey
            do { try persist { $0.remove(macKey) } } catch { collection.remove(macKey) }
            pushRegistrations.remove(saved.deviceId)
            notificationKeys?.remove(forMac: macKey)
            if let identityRing {
                try? identityRing.destroy(publicKey: saved.devicePublicKey)
            }
        }
        if identityRing == nil { try? identityStore.destroy() }
        identity = try? identityStore.loadOrCreate()
        state = restingState
    }

    private func pairing(_ macPublicKey: String?) -> PairedDeviceRecord? {
        guard let macPublicKey else { return record }
        return collection[macPublicKey]
    }

    /// The saved copy of the same enrollment, if it is still there. A Mac
    /// paired again is a different enrollment.
    private func current(_ saved: PairedDeviceRecord) -> PairedDeviceRecord? {
        collection[saved.mac.publicKey].flatMap { $0.deviceId == saved.deviceId ? $0 : nil }
    }

    /// Ends the enrollment a new pairing with the same Mac replaced.
    /// Otherwise that Mac would keep alerting this phone twice.
    private func retire(_ replaced: PairedDeviceRecord) async {
        try? identityRing?.destroy(publicKey: replaced.devicePublicKey)
        pushRegistrations.remove(replaced.deviceId)
        await tellControlPlaneRevoked(replaced)
    }

    private func tellControlPlaneRevoked(_ saved: PairedDeviceRecord) async {
        guard let token = saved.accessToken else { return }
        // Revocation removes the registration server-side as well; this is
        // the explicit half in case the revoke call itself fails.
        try? await clientFactory(saved.controlPlane).unregisterPush(accessToken: token)
        try? await clientFactory(saved.controlPlane).revoke(deviceId: saved.deviceId, accessToken: token)
    }

    private func markRevoked(_ saved: PairedDeviceRecord) {
        guard var updated = current(saved), !updated.revoked else { return }
        updated.revoked = true
        // The token is useless once revoked; keeping it would be one more
        // credential on disk for no reason.
        updated.accessToken = nil
        do { try persist { $0.save(updated) } } catch { collection.save(updated) }
        settle()
    }
}

#if canImport(UIKit) && !os(macOS)
import UIKit

/// `UIDevice.name` is main-actor-isolated; this keeps that isolation in one
/// place instead of spreading it through the model.
enum UIDeviceName {
    @MainActor
    static var current: String {
        let name = UIDevice.current.name
        return name.isEmpty ? UIDevice.current.model : name
    }
}
#endif
