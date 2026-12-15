import AppKit
import SwiftUI
import LatchUninstallCore

struct UninstallView: View {
    @ObservedObject var store: SessionStore
    let beginHandoff: (URL, UninstallOptions) throws -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var keepData = false
    @State private var stopSessions = false
    @State private var preview: UninstallReport?
    @State private var checkedSelection: Selection?
    @State private var error: String?

    private struct Selection: Equatable {
        let path: String
        let keepData: Bool
    }

    private var selection: Selection { .init(path: store.activeCLIPath, keepData: keepData) }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Uninstall Latch").font(.title2.bold())
            Text("Latch will quit before cleanup. The uninstall helper will show local and remote results and tell you how to remove the app in Finder.")
            Text(selection.path)
                .font(.system(.caption, design: .monospaced))
                .textSelection(.enabled)
            Toggle("Keep nonsecret Latch history and settings", isOn: $keepData)
            Toggle("Allow Latch to stop running sessions", isOn: $stopSessions)
            Text("Stopping a session ends its agent or terminal process. Uninstall still removes credentials and attempts to revoke this Mac’s remote access when history and settings are kept.")
                .font(.callout)
                .foregroundStyle(.secondary)

            if let error {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            }
            if checkedSelection == selection, let preview {
                ScrollView {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(preview.steps.indices, id: \.self) { index in
                            let step = preview.steps[index]
                            VStack(alignment: .leading, spacing: 2) {
                                Text(step.message)
                                if let path = step.path {
                                    Text(path).font(.caption).foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .textSelection(.enabled)
                }
            } else if error == nil {
                ProgressView("Checking what Latch can remove…")
            }
            Spacer(minLength: 0)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Quit and Uninstall", role: .destructive) {
                    do {
                        try beginHandoff(
                            URL(fileURLWithPath: selection.path),
                            .init(keepData: keepData, stopSessions: stopSessions)
                        )
                    } catch {
                        self.error = error.localizedDescription
                    }
                }
                .disabled(checkedSelection != selection || preview?.status == .refused)
            }
        }
        .padding(24)
        .frame(minWidth: 470, minHeight: 420)
        .task(id: selection) {
            let requested = selection
            error = nil
            do {
                let report = try await DesktopUninstall.preview(
                    executable: URL(fileURLWithPath: requested.path), keepData: requested.keepData
                )
                guard !Task.isCancelled else { return }
                preview = report
                checkedSelection = requested
                if report.status == .refused {
                    error = "Latch refused the preview. Resolve the issues below and reopen this window."
                } else if report.status == .partial {
                    error = "Some items could not be previewed. Review the details below before deciding whether to proceed."
                }
            } catch {
                guard !Task.isCancelled else { return }
                self.error = error.localizedDescription
            }
        }
    }
}
