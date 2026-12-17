import Foundation

@testable import LatchMobileKit

// MARK: - Discovery

/// The endpoints a current Mac serves to every paired phone.
let coreEndpoints = #""sessions":true,"preview":true,"terminal":true,"conversation":true"#
/// `coreEndpoints` plus folder browsing and session creation.
let creationEndpoints = coreEndpoints + #","browseDirectories":true,"createSession":true"#

/// A `/v2/capabilities` body. `endpoints` and `features` are the members of
/// those two objects, spelled out by each caller so a test advertises exactly
/// the routes it means to.
func gatewayCapabilitiesJSON(
    protocolVersion: Int = 2,
    productVersion: String = "2.0.0",
    endpoints: String,
    features: String = #""exclusiveTerminal":true"#,
    gatewayInstanceID: String = "gw-a-b"
) -> String {
    """
    {"protocolVersion":\(protocolVersion),"productVersion":"\(productVersion)",
     "capabilities":{"create":true,"openViewer":true,"localAttach":true,
      "cloudAttach":false,"selfUpdate":true,"extensions":[]},
     "endpoints":{\(endpoints)},
     "features":{\(features)},"gatewayInstanceId":"\(gatewayInstanceID)",
     "operationRetentionSeconds":600}
    """
}

// MARK: - Pairing

extension PairedDeviceRecord {
    /// The phone paired to one Mac. `pairedAt` defaults to now, as the
    /// record's own initializer does.
    static func test(
        permission: DevicePermission = .control,
        macID: String = "mac",
        macKeyByte: String = "22",
        accessToken: String? = nil,
        pairedAt: Date? = nil
    ) -> PairedDeviceRecord {
        PairedDeviceRecord(
            deviceId: "phone",
            name: "Phone",
            devicePublicKey: String(repeating: "11", count: 32),
            mac: PairedMac(deviceId: macID, publicKey: String(repeating: macKeyByte, count: 32), name: "Mac"),
            permission: permission,
            comparison: "0123 4567 89ab cdef",
            pairedAt: pairedAt ?? Date(),
            controlPlane: URL(string: "https://control.example")!,
            accessToken: accessToken
        )
    }
}

/// An app model whose paired gateway is `StubProtocol` at `mac.local`, over
/// `linkConnector` when given and an always-ready link otherwise. Every other
/// input is `AppModel`'s own default except the folder store, which is in
/// memory, and the terminal unlock: a 600-second grace behind
/// `authenticator`, or `AppModel`'s own unlock when that is nil.
@MainActor
func makePairedModel(
    linkConnector: (any RemoteLinkConnecting)? = nil,
    gatewayToken: @escaping @Sendable (PairedDeviceRecord) -> String = { _ in "token" },
    presentationStore: any SessionPresentationStoring = UserDefaultsSessionPresentationStore(),
    terminalSizeStore: any TerminalSizeStoring = UserDefaultsTerminalSizeStore(),
    newSessionFolderStore: any NewSessionFolderStoring = MemoryNewSessionFolderStore(),
    authenticator: (any DeviceOwnerAuthenticating)? = StubDeviceOwnerAuthenticator(),
    terminalConnector: AppModel.TerminalConnecting? = nil,
    ownerClock: @escaping @Sendable () -> Date = { Date() },
    loadsSavedChatCatalog: Bool = true,
    deliveredAlerts: (any DeliveredAlertCenter)? = nil,
    watchesAttention: Bool = true,
    conversationStorage: @escaping @MainActor (PairedDeviceRecord, String) -> any ConversationStoreStorage = { _, _ in
        FileConversationStoreStorage()
    }
) -> AppModel {
    var terminalUnlock: TerminalUnlock?
    if let authenticator {
        terminalUnlock = TerminalUnlock(authenticator: authenticator, grace: 600, now: ownerClock)
    }
    return AppModel(
        linkConnector: linkConnector,
        pairedGatewayFactory: { record in
            LatchGateway(
                link: try GatewayLink(address: "https://mac.local:8787", token: gatewayToken(record)),
                session: StubProtocol.session()
            )
        },
        presentationStore: presentationStore,
        terminalSizeStore: terminalSizeStore,
        newSessionFolderStore: newSessionFolderStore,
        terminalConnector: terminalConnector,
        terminalUnlock: terminalUnlock,
        loadsSavedChatCatalog: loadsSavedChatCatalog,
        deliveredAlerts: deliveredAlerts,
        watchesAttention: watchesAttention,
        conversationStorage: conversationStorage
    )
}

// MARK: - Waiting

/// Counts calls from any thread, such as terminal sockets the model dials.
final class LockedCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    var value: Int { lock.withLock { count } }
    func increment() { lock.withLock { count += 1 } }
}

/// Polls `condition` until it holds or `timeout` passes, for state a
/// background task will produce. Returns whether it held.
@MainActor
@discardableResult
func waitUntil(timeout: Duration = .seconds(2), _ condition: () -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(5))
    }
    return condition()
}
