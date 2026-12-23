import LatchMobileKit
import LatchNotificationKit
import LatchTransportNative
import Network
import SwiftUI
import UserNotifications

@main
struct LatchMobileApp: App {
    @UIApplicationDelegateAdaptor(PushDelegate.self) private var pushDelegate

    // The reporter is built first because both halves need the same one: the
    // transport writes the selected path into it, and the model reads it for
    // the Settings indicator.
    @State private var model: AppModel = {
        let pathReporter = RemotePathReporter()
        return AppModel(
            linkConnector: NativeRemoteLinkConnector(
                identityStore: LatchMobileApp.identities, pathReporter: pathReporter
            ),
            pathReporter: pathReporter,
            macFolderStore: { UserDefaultsNewSessionFolderStore.forMac($0) },
            notificationKeys: LatchMobileApp.notificationKeys,
            deliveredAlerts: NotificationCenterAlerts()
        )
    }()
    @State private var pairing = PairingModel(
        identities: LatchMobileApp.identities,
        devices: KeychainPairedDeviceCollectionStore(),
        notificationKeys: LatchMobileApp.notificationKeys,
        enrollmentProvider: NativeRemoteEnrollmentProvider(identityStore: LatchMobileApp.identities)
    )
    /// One identity and one notification key per paired Mac, read by pairing,
    /// the link, and (the notification keys) the service extension.
    private static let identities = KeychainDeviceIdentityRing()
    private static let notificationKeys = NotificationKeyRing.keychain(
        accessGroup: Bundle.main.object(forInfoDictionaryKey: "LatchKeychainAccessGroup") as? String
    )
    /// One runner for the whole app so a launch argument from the USB
    /// harness can start it before Settings is ever shown.
    @State private var diagnostics = DiagnosticsRunner()

    var body: some Scene {
        WindowGroup {
#if DEBUG
            // Screenshot harnesses for the chat screen and the composer's
            // dictation states; Debug builds only (see `ChatScreenshotHarness`
            // and `DictationHarness`).
            if let harness = ChatScreenshotHarness.current {
                harness
            } else if let harness = DictationHarness.current {
                harness
            } else {
                app
            }
#else
            app
#endif
        }
    }

    private var app: some View {
        RootView()
            .environment(model)
            .environment(pairing)
            .environment(diagnostics)
            .task {
                await pairing.restore()
                // After the restore: a tapped alert that launched the app may
                // choose which of the paired Macs to connect to.
                pushDelegate.pairing = pairing
                pushDelegate.model = model
                // The Mac may have changed this grant while the phone was
                // closed. Read it before the paired route snapshots the
                // record, so the first session tap is never based on the
                // permission saved at pairing time.
                await pairing.refreshPermission()
                let launch = DiagnosticsLaunchOptions.current
                if let skip = launch.skipLAN { await model.setDiagnosticsSkipLAN(skip) }
                await model.connectPairedDevice(pairing.record)
                await PushDelegate.requestRegistration()
                if launch.autoRuns, pairing.record != nil {
                    diagnostics.settings = launch.applied(to: diagnostics.settings)
                    diagnostics.run(subject: model)
                }
            }
            .onChange(of: diagnostics.isRunning) { _, running in
                // A measured run needs the screen on; the phone is on USB
                // for these runs, so the idle timer is the only thing that
                // would end it early.
                UIApplication.shared.isIdleTimerDisabled = running
            }
    }
}

/// Receives the APNs device token and hands it to the pairing model, which
/// registers it with the paired device credential, and opens the session an
/// alert names when it is tapped.
///
/// The control plane's payload is a fixed sentence. The notification service
/// extension rewrites it locally from the sealed blob and leaves the session
/// id in `userInfo`; an alert it could not open has none, and tapping it
/// simply brings the app forward to the list.
final class PushDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    @MainActor var pairing: PairingModel?
    /// Set once the scene's model exists. A tap that launched the app can
    /// arrive first; it waits in `pendingTap` until then.
    @MainActor var model: AppModel? {
        didSet { openPendingSession() }
    }
    @MainActor private var pendingTap: (sessionID: String, incidentID: String?, macPublicKey: String?)?

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        return true
    }

    /// Asks for alert permission, then for a token. Both are best effort: a
    /// refusal leaves the app exactly as functional, only quieter.
    @MainActor
    static func requestRegistration() async {
        let center = UNUserNotificationCenter.current()
        let settings = await center.notificationSettings()
        switch settings.authorizationStatus {
        case .notDetermined:
            guard (try? await center.requestAuthorization(options: [.alert, .sound])) == true else { return }
        case .denied:
            return
        default:
            break
        }
        UIApplication.shared.registerForRemoteNotifications()
    }

    func application(
        _ application: UIApplication,
        didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
    ) {
        Task { @MainActor in await pairing?.pushTokenReceived(deviceToken) }
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        // Best effort by design. Nothing about the link depends on push.
    }

    /// A generic alert while the app is in front is noise: the screens are
    /// already live. Suppress the banner there; the notification still lands
    /// in the list when the app is backgrounded.
    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        []
    }

    /// A tapped alert opens the session it named, after reading the session
    /// and its incident again. Nothing in the alert is acted on, and the
    /// screen it lands on is under the same grant as a tap on the row.
    @MainActor
    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
              let sessionID = AttentionNotification.sessionID(in: response.notification.request.content.userInfo),
              SessionDeepLink.url(forSession: sessionID) != nil
        else { return }
        let userInfo = response.notification.request.content.userInfo
        pendingTap = (
            sessionID,
            AttentionNotification.incidentID(in: userInfo),
            AttentionNotification.macPublicKey(in: userInfo)
        )
        openPendingSession()
    }

    @MainActor
    private func openPendingSession() {
        guard let model, let pairing, let tap = pendingTap else { return }
        pendingTap = nil
        // The alert may be from a paired Mac that is not the one in use.
        if let mac = tap.macPublicKey, !model.use(mac, from: pairing) {
            model.refuseAttentionOpen(sessionID: tap.sessionID)
            return
        }
        Task {
            await model.openAttention(
                sessionID: tap.sessionID, incidentID: tap.incidentID, macPublicKey: tap.macPublicKey
            )
        }
    }
}

extension AppModel {
    /// Makes another paired Mac the one in use. `RootView` connects whatever
    /// pairing is in use, so this only has to say which; it connects itself
    /// when that Mac was already chosen but had been disconnected.
    ///
    /// Returns false when this phone is not paired with that Mac.
    @discardableResult
    func use(_ macPublicKey: String, from pairing: PairingModel) -> Bool {
        let previous = pairing.record?.mac.publicKey
        guard let record = pairing.select(macPublicKey) else { return false }
        prepareToSwitch(to: record)
        if previous == macPublicKey, linkState == .unlinked {
            Task { await connectPairedDevice(record) }
        }
        return true
    }
}

/// Notification Center for the kit, which decides which delivered incident
/// alerts have resolved and should come down.
struct NotificationCenterAlerts: DeliveredAlertCenter {
    func deliveredAlerts() async -> [DeliveredAlert] {
        await UNUserNotificationCenter.current().deliveredNotifications().map { notification in
            DeliveredAlert(
                identifier: notification.request.identifier,
                incidentID: AttentionNotification.incidentID(in: notification.request.content.userInfo),
                macPublicKey: AttentionNotification.macPublicKey(in: notification.request.content.userInfo)
            )
        }
    }

    func removeDeliveredAlerts(identifiers: [String]) async {
        UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: identifiers)
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(PairingModel.self) private var pairing
    @Environment(\.scenePhase) private var scenePhase
    @AppStorage("appearanceMode") private var appearanceMode = AppearanceMode.system.rawValue
    /// Whether the last phase change actually suspended the app, so returning
    /// to the front only reconnects when there is something to reconnect.
    @State private var suspended = false
    @State private var pathMonitor = NetworkPathObserver()

    var body: some View {
        // One screen at the root. Settings is a sheet over it, and a
        // `latch://` link is handled there, where the sheet and the stack are.
        SessionsView()
        .task {
            // A real path change is one immediate retry through the same
            // owner: a backoff is cut short, a live link is probed. There is
            // no second reconnect loop here.
            for await _ in pathMonitor.changes() {
                guard !suspended else { continue }
                await model.networkPathChanged()
            }
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .background:
                // Background means nothing is held: the loopback adapter and
                // its capability, the native link, conversation sockets, and
                // any terminal surface all go. iOS suspends a quiet process;
                // push is not a way to keep any of them alive.
                suspended = true
                model.suspendPairedTransport()
                model.suspendConversations()
                // While attached, the phone holds the session's only surface.
                // A phone suspended with the socket open holds it hostage from
                // a locked pocket; the gateway's 4408 slow-client eviction
                // bounds the damage, but relying on being evicted is not a
                // design.
                model.suspendTerminals()
            case .inactive:
                // Not the same thing as backgrounded. A pulled-down
                // notification centre, an incoming call banner, the app
                // switcher, and the Face ID prompt in front of the terminal
                // itself all land here, and tearing the route down for each of
                // them would make the phone reconnect constantly. The surface
                // is held, but on a clock: no input for a couple of minutes and
                // it goes back to the Mac.
                model.beginTerminalIdleCountdown()
            case .active:
                model.cancelTerminalIdleCountdown()
                // What resolved while the app was away takes its alert down.
                // After a real suspension the new link's discovery does this.
                if !suspended { Task { await model.refreshAttention() } }
                // Terminals are deliberately absent from what comes back.
                // `resumeAfterSuspension` resumes conversations because that is
                // free; reattaching is another steal, so it returns to
                // `.closed(.detached)` with a Reattach button the user presses.
                //
                // Only after a real suspension: repeating discovery every time
                // the app merely regains focus would rebuild the whole route
                // behind every Face ID prompt.
                guard suspended else { return }
                suspended = false
                Task {
                    // A revoke or a permission change happens on the Mac while
                    // the phone is away, so returning to the foreground re-reads
                    // it before rebuilding the paired route. Otherwise that
                    // route snapshots the stale, pre-suspension permission.
                    await pairing.refreshPermission()
                    await pairing.registerPushIfPossible()
                    await model.resumeAfterSuspension()
                }
            @unknown default:
                break
            }
        }
        .onChange(of: pairing.records.count, initial: true) { _, count in
            model.hasOtherPairedMacs = count > 1
        }
        .onChange(of: pairing.record) { previous, record in
            // Unpaired, not switched away from: what it supplied goes too,
            // unsent messages included.
            if let previous, model.macPublicKey == previous.mac.publicKey,
               !pairing.records.contains(where: { $0.mac.publicKey == previous.mac.publicKey }) {
                model.unlink()
            }
            // A permission-only update needs no transport teardown. Requests
            // are authorized again by the Mac; this only updates what the UI
            // may offer immediately.
            if !model.applyPairedDeviceRecord(record) {
                Task {
                    await model.connectPairedDevice(record)
                    await pairing.registerPushIfPossible()
                }
            }
        }
        .onChange(of: model.linkSnapshot.generation) { _, _ in
            guard model.linkSnapshot.state == .ready,
                  let permission = model.linkSnapshot.permission,
                  permission != pairing.record?.permission else { return }
            Task { await pairing.refreshPermission() }
        }
        .preferredColorScheme(AppearanceMode(rawValue: appearanceMode)?.colorScheme)
    }
}

/// Network path changes as an async sequence, coalesced. Interface changes
/// (Wi-Fi to cellular, a VPN coming up) are hints for the one link owner,
/// never proof that the gateway is reachable.
@MainActor
final class NetworkPathObserver {
    private let monitor = NWPathMonitor()
    private var lastStatus: NWPath.Status?
    private var lastInterfaces: Set<NWInterface.InterfaceType> = []

    func changes() -> AsyncStream<Void> {
        AsyncStream { continuation in
            monitor.pathUpdateHandler = { [weak self] path in
                Task { @MainActor in
                    guard let self else { return }
                    let interfaces = Set(path.availableInterfaces.map(\.type))
                    let changed = self.lastStatus != nil
                        && (self.lastStatus != path.status || self.lastInterfaces != interfaces)
                    self.lastStatus = path.status
                    self.lastInterfaces = interfaces
                    if changed, path.status == .satisfied { continuation.yield(()) }
                }
            }
            monitor.start(queue: DispatchQueue(label: "dev.cooperativ.latch.network-path"))
            continuation.onTermination = { [monitor] _ in monitor.cancel() }
        }
    }
}
