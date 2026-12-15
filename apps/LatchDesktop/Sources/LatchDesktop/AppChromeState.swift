import Foundation
import AppKit
import LatchUninstallCore

/// App-level chrome that the menu bar label and `.commands` block may observe.
///
/// Session list churn must never invalidate this object: SwiftUI rebuilds the
/// macOS main menu on every App-body invalidation, and AppKit accumulates
/// NSKeyValueDependency records on each rebuild.
@MainActor
final class AppChromeState: ObservableObject {
    @Published private(set) var runningCount = 0
    @Published private(set) var canCreateSessions = false

    func update(runningCount: Int, canCreateSessions: Bool) {
        if self.runningCount != runningCount {
            self.runningCount = runningCount
        }
        if self.canCreateSessions != canCreateSessions {
            self.canCreateSessions = canCreateSessions
        }
    }
}

/// Owns long-lived controllers without making `App.body` observe them.
@MainActor
final class DesktopRuntime {
    let store: SessionStore
    let updates = UpdateController()
    let remoteAccess = RemoteAccessController()
    let attention: AttentionStore
    // Keep the parent's write end open until the process exits.
    private var uninstallLifetime: Pipe?

    init() {
        let store = SessionStore()
        self.store = store
        var client: LatchClient?
        attention = AttentionStore(
            notifier: AttentionNotifier(center: SystemAttentionNotificationCenter()),
            environment: {
                guard let capabilities = store.cliCapabilities else { return nil }
                // A client of its own, so attention reads never queue ahead
                // of a session action.
                if client?.executableURL.path != store.activeCLIPath {
                    client = LatchClient(executableURL: URL(fileURLWithPath: store.activeCLIPath))
                }
                return (client!, capabilities.capabilities.extensions.contains("attention"))
            }
        )
    }

    func beginUninstall(executable: URL, options: UninstallOptions) throws {
        guard uninstallLifetime == nil else { return }
        guard !updates.isInstalling else {
            throw UninstallHandoffError.updateInstalling
        }
        guard store.activeCLIPath == executable.path else {
            throw UninstallHandoffError.selectionChanged
        }
        let app = DesktopAppLocation(Bundle.main.bundleURL)
        guard app.isAppBundle, FileManager.default.isExecutableFile(atPath: app.helperURL.path) else {
            throw DesktopUninstall.Failure.missingHelper
        }
        let lifetime = Pipe()
        let helper = Process()
        helper.executableURL = app.helperURL
        helper.arguments = ["--desktop-handoff", executable.path, app.url.path]
            + (options.keepData ? ["--keep-data"] : [])
            + (options.stopSessions ? ["--stop-sessions"] : [])
        helper.standardInput = lifetime
        try helper.run()
        uninstallLifetime = lifetime
        RemoteAccessController.terminateHelpers()
        NSApp.terminate(nil)
    }
}

private enum UninstallHandoffError: LocalizedError {
    case updateInstalling, selectionChanged

    var errorDescription: String? {
        switch self {
        case .updateInstalling: return "Latch is installing an update. Open Uninstall Latch again after the update finishes."
        case .selectionChanged: return "The selected CLI changed. Preview the new selection before uninstalling."
        }
    }
}
