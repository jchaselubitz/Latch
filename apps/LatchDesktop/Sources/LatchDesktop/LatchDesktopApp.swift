import SwiftUI
import AppKit
import UserNotifications

@main
struct LatchDesktopApp: App {
    @NSApplicationDelegateAdaptor(LatchDesktopAppDelegate.self) private var appDelegate
    /// Menu bar label + `.commands` observe only this small object so session
    /// list churn cannot reach `-[NSApplication setMainMenu:]`.
    @StateObject private var chrome = AppChromeState()
    /// Controllers live here without being `@StateObject`s on `App`, so their
    /// `@Published` traffic does not invalidate the scene graph at the root.
    @State private var runtime = DesktopRuntime()
    @Environment(\.openWindow) private var openWindow

    var body: some Scene {
        WindowGroup("Latch", id: "sessions") {
            SessionsView(
                store: runtime.store,
                updates: runtime.updates,
                remoteAccess: runtime.remoteAccess,
                attention: runtime.attention,
                openSettings: openSettingsWindow
            )
                .frame(minWidth: 900, minHeight: 500)
                // A `latch://` link goes to the window already open.
                .handlesExternalEvents(preferring: ["sessions"], allowing: ["*"])
                .onOpenURL { url in
                    if let target = AttentionTarget(url: url) { AttentionRouter.shared.route(target) }
                }
                .onAppear {
                    // Keep the SwiftUI scene action available after its last
                    // window closes so a Dock click can reopen the main screen.
                    appDelegate.openMainWindow = { openSessionsWindow() }
                }
                .task {
                    let store = runtime.store
                    let remoteAccess = runtime.remoteAccess
                    let attention = runtime.attention
                    store.attachChrome(chrome)
                    store.addCompanionRefresh { await remoteAccess.refresh() }
                    store.addCompanionRefresh { await attention.refresh() }
                    store.start()
                    attention.startWatching()
                    // Links and notification clicks queued during launch run now.
                    AttentionRouter.shared.handler = { target in
                        showSessionsWindow()
                        Task { await store.navigate(to: target, attention: attention) }
                    }
                    runtime.updates.startAutomaticChecks()
                    // Remote access never turns itself on: this only resumes
                    // supervision when the user already left it enabled.
                    // Polling is owned by SessionStore's companion refresh.
                    await remoteAccess.restoreIfEnabled()
                }
        }
        .defaultSize(width: 1120, height: 700)
        // With no window open, a `latch://sessions/…` link opens this one.
        .handlesExternalEvents(matching: ["sessions"])
        .commands {
            CommandGroup(replacing: .appSettings) {
                Button("Settings…", action: openSettingsWindow)
                    .keyboardShortcut(",", modifiers: .command)
            }
            // The App menu is where macOS users look for this, and it is the
            // one command that has to work when no session is selected and the
            // CLI is missing entirely.
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") {
                    openSessionsWindow()
                    Task { await runtime.updates.check(userInitiated: true) }
                }
                Button("Uninstall Latch…") {
                    openWindow(id: "uninstall")
                    NSApp.activate(ignoringOtherApps: true)
                }
            }

            // Replacing the default New Window item gives Latch an explicit File
            // menu with the action users actually need to start their work.
            CommandGroup(replacing: .newItem) {
                Button("New Session…") {
                    runtime.store.shouldPresentNewSession = true
                    openSessionsWindow()
                }
                .keyboardShortcut("n", modifiers: .command)
                .disabled(!chrome.canCreateSessions)
            }

            CommandMenu("Session") {
                Button("Refresh") {
                    Task { await runtime.store.refresh(showsProgress: true) }
                }
                .keyboardShortcut("r", modifiers: .command)

                Button("Prune…") {
                    runtime.store.shouldPresentPrune = true
                    openSessionsWindow()
                }
            }
        }

        MenuBarExtra {
            MenuBarSessionsView(
                store: runtime.store,
                updates: runtime.updates,
                remoteAccess: runtime.remoteAccess,
                attention: runtime.attention
            ) {
                openSessionsWindow()
            } openSettings: {
                openSettingsWindow()
            } checkForUpdates: {
                if let update = runtime.updates.pendingUpdate {
                    Task { await runtime.updates.install(update) }
                } else {
                    openSessionsWindow()
                    Task { await runtime.updates.check(userInitiated: true) }
                }
            }
        } label: {
            Label {
                Text("Latch \(chrome.runningCount)")
            } icon: {
                Image(nsImage: Self.menuBarImage)
                    .renderingMode(.template)
            }
        }
        .menuBarExtraStyle(.window)

        Window("Settings", id: "settings") {
            SettingsView(
                store: runtime.store,
                updates: runtime.updates,
                remoteAccess: runtime.remoteAccess,
                attention: runtime.attention
            )
        }
        .handlesExternalEvents(matching: [])

        Window("Uninstall Latch", id: "uninstall") {
            UninstallView(store: runtime.store, beginHandoff: runtime.beginUninstall)
        }
        .defaultSize(width: 580, height: 500)
        .handlesExternalEvents(matching: [])
    }

    private func openSessionsWindow() {
        openWindow(id: "sessions")
        NSApp.activate(ignoringOtherApps: true)
    }

    /// Brings the sessions window forward without opening a second one.
    private func showSessionsWindow() {
        let existing = NSApp.windows.first {
            $0.identifier?.rawValue.hasPrefix("sessions") == true && ($0.isVisible || $0.isMiniaturized)
        }
        guard let existing else { return openSessionsWindow() }
        existing.deminiaturize(nil)
        existing.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    private func openSettingsWindow() {
        openWindow(id: "settings")
        NSApp.activate(ignoringOtherApps: true)
    }

    private static let menuBarImage: NSImage = {
        guard let url = Bundle.main.url(
            forResource: "latch-glyph@2x",
            withExtension: "png"
        ), let image = NSImage(contentsOf: url) else {
            return NSImage(systemSymbolName: "rectangle.stack", accessibilityDescription: "Latch")
                ?? NSImage()
        }

        image.size = NSSize(width: 18, height: 18)
        image.isTemplate = true
        return image
    }()
}

private final class LatchDesktopAppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    var openMainWindow: (() -> Void)?

    // Set before launch finishes, or a click that started the app is lost.
    func applicationWillFinishLaunching(_ notification: Notification) {
        if SystemAttentionNotificationCenter.isAvailable {
            UNUserNotificationCenter.current().delegate = self
        }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
              let target = AttentionTarget(userInfo: response.notification.request.content.userInfo)
        else { return }
        await MainActor.run { AttentionRouter.shared.route(target) }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        guard !flag else { return true }
        openMainWindow?()
        return false
    }
}
