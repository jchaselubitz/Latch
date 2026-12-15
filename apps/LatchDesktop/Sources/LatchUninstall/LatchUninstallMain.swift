import AppKit
import SwiftUI
import LatchUninstallCore

@main
enum LatchUninstallMain {
    @MainActor
    static func main() {
        let arguments = Array(CommandLine.arguments.dropFirst())
        guard arguments.count >= 3, arguments[0] == "--desktop-handoff",
              arguments[1].hasPrefix("/"), arguments[2].hasPrefix("/"),
              arguments.dropFirst(3).allSatisfy({ ["--keep-data", "--stop-sessions"].contains($0) })
        else { return }

        let application = NSApplication.shared
        let delegate = UninstallDelegate(
            executable: URL(fileURLWithPath: arguments[1]),
            location: DesktopAppLocation(URL(fileURLWithPath: arguments[2])),
            options: .init(
                keepData: arguments.contains("--keep-data"), stopSessions: arguments.contains("--stop-sessions")
            )
        )
        application.delegate = delegate
        application.setActivationPolicy(.regular)
        withExtendedLifetime(delegate) { application.run() }
    }
}

@MainActor
private final class UninstallDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let executable: URL
    private let location: DesktopAppLocation
    private let options: UninstallOptions
    private let presentation = UninstallPresentation()
    private var window: NSWindow?

    init(executable: URL, location: DesktopAppLocation, options: UninstallOptions) {
        self.executable = executable
        self.location = location
        self.options = options
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 650, height: 500),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "Latch Uninstall"
        window.contentMinSize = NSSize(width: 520, height: 360)
        window.contentView = NSHostingView(rootView: UninstallResultView(
            presentation: presentation, location: location, executable: executable
        ))
        window.delegate = self
        window.center()
        self.window = window
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        Task {
            do {
                presentation.state = .finished(try await DesktopUninstall.afterDesktopExit(
                    .standardInput, executable: executable, options: options
                ))
            } catch {
                presentation.state = .failed(error.localizedDescription)
            }
        }
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool { !presentation.isRunning }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        presentation.isRunning ? .terminateCancel : .terminateNow
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@MainActor
private final class UninstallPresentation: ObservableObject {
    enum State {
        case working
        case finished(DesktopUninstallResult)
        case failed(String)
    }

    @Published var state = State.working
    var isRunning: Bool {
        if case .working = state { return true }
        return false
    }
}

private struct UninstallResultView: View {
    @ObservedObject var presentation: UninstallPresentation
    let location: DesktopAppLocation
    let executable: URL

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            switch presentation.state {
            case .working:
                ProgressView("Waiting for Latch to quit and running cleanup…")
                Text("Keep this window open while Latch checks sessions, local files and remote access.")
                Spacer()
            case .finished(let result):
                Text(result.cli.status == .refused ? "Uninstall refused" : "Uninstall results")
                    .font(.title2.bold())
                ScrollView {
                    Text(details(result))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .textSelection(.enabled)
                }
                if result.cli.status != .refused {
                    Text(location.removalInstructions)
                    Text(location.url.path).font(.caption).textSelection(.enabled)
                }
                HStack {
                    Button("Copy Results") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(details(result), forType: .string)
                    }
                    if let path = result.cli.savedResultPath {
                        Button("Show Saved CLI Result") {
                            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
                        }
                    }
                    Spacer()
                    if result.cli.status != .refused, location.isAppBundle, !location.isTranslocated {
                        Button("Show App in Finder") {
                            NSWorkspace.shared.activateFileViewerSelecting([location.url])
                        }
                    }
                    Button("Close") { NSApp.terminate(nil) }.keyboardShortcut(.defaultAction)
                }
            case .failed(let message):
                Text("Uninstall result unavailable").font(.title2.bold())
                Text(message).textSelection(.enabled)
                Spacer()
                Button("Close") { NSApp.terminate(nil) }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(24)
    }

    private func details(_ result: DesktopUninstallResult) -> String {
        let report = result.cli
        var lines = [
            "Selected CLI: \(executable.path)",
            "Local CLI cleanup: \(statusLabel(report.localStatus))",
            "Remote revocation: \(statusLabel(report.remoteStatus))",
            "Desktop preferences: \(preferenceLabel(result.preferences))"
        ]
        if let host = report.host {
            lines.append("Host \(host.deviceId) at \(host.controlPlaneOrigin)")
        }
        if report.status == .refused {
            lines.append("Resolve the reported issue and retry. To authorize stopping sessions, reopen the menu and select “Allow Latch to stop running sessions.”")
        } else if report.localStatus != .complete {
            lines.append("Retry local cleanup with the same CLI and Latch home. If the CLI was removed, reinstall a verified copy first.")
        }
        if result.preferences == .failed {
            lines.append("After the CLI cleanup is complete, quit Desktop and retry removing its preference domain using the manual steps in the uninstall documentation.")
        }
        if report.status != .refused, [.unverified, .partial].contains(report.remoteStatus) {
            if report.savedResultPath != nil {
                lines.append("Remote revocation needs follow-up. Give the saved CLI result to the control-plane operator for recovery.")
            } else {
                lines.append("Remote revocation is unconfirmed. Copy these results for the control-plane operator.")
            }
        }
        for step in report.steps {
            lines.append("")
            lines.append("[\(step.scope), \(step.status.replacingOccurrences(of: "_", with: " "))] \(step.message)")
            if let path = step.path { lines.append(path) }
            if let recovery = step.recovery { lines.append(recovery) }
        }
        return lines.joined(separator: "\n")
    }

    private func statusLabel(_ status: UninstallReport.Status) -> String {
        switch status {
        case .complete: return "Complete"
        case .partial: return "Incomplete"
        case .refused: return "Refused"
        case .unverified: return "Unconfirmed"
        case .notApplicable: return "Not applicable"
        }
    }

    private func preferenceLabel(_ result: DesktopPreferenceResult) -> String {
        switch result {
        case .removed: return "Removed"
        case .kept: return "Kept as requested"
        case .pending: return "Kept pending local CLI cleanup"
        case .failed: return "Removal failed"
        }
    }
}
