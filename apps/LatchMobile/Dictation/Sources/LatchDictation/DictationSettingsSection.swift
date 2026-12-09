import SwiftUI

/// Settings' Dictation section. Builds without DictationKit show nothing.
public struct DictationSettingsSection: View {
    public init() {}

    public var body: some View {
#if LATCH_DICTATIONKIT
        DictationModelSection()
#else
        EmptyView()
#endif
    }
}

#if LATCH_DICTATIONKIT
import DictationKit

/// The app's one model installer, so a download keeps going when Settings
/// closes and every Settings screen shows the same progress.
@MainActor
private enum SharedModelInstaller {
    static let installer = ParakeetModelInstaller()
}

/// The shared speech model: whether it is on this iPhone, and a download of
/// it when it is not. The model lives in the App Group Latch shares with
/// Overlord, so a copy either app installed is found here with no download.
private struct DictationModelSection: View {
    @State private var installer = SharedModelInstaller.installer
    @AppStorage("dictation.model.allowsCellular") private var allowsCellular = false
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        Section {
            statusRow
            if case .downloading = installer.state {
                EmptyView()
            } else if installer.state != .installed {
                Toggle("Download over cellular", isOn: $allowsCellular)
                    .accessibilityIdentifier("settings.dictation.cellular")
            }
        } header: {
            Text("Dictation")
        } footer: {
            Text(footer)
        }
        // Another app may have installed (or removed) the model since this
        // screen last looked; the disk is the answer, not this process.
        .onAppear { installer.refresh() }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { installer.refresh() }
        }
    }

    @ViewBuilder
    private var statusRow: some View {
        switch installer.state {
        case .installed:
            LabeledContent("Speech model") {
                Label("Installed", systemImage: "checkmark.circle.fill")
                    .labelStyle(.titleAndIcon)
                    .foregroundStyle(.green)
            }
            .accessibilityIdentifier("settings.dictation.status")
        case .notInstalled:
            modelRow(detail: "Not downloaded · \(Self.downloadSize)") {
                Button("Download") { install() }
                    .accessibilityIdentifier("settings.dictation.download")
            }
        case let .downloading(progress):
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("Downloading speech model")
                    Spacer()
                    Button("Cancel", role: .cancel) { installer.cancel() }
                        .accessibilityIdentifier("settings.dictation.cancel")
                }
                ProgressView(value: progress.fractionCompleted)
                Text(Self.progressText(progress))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("settings.dictation.status")
        case let .failed(reason):
            modelRow(detail: reason) {
                Button("Try again") { install() }
                    .accessibilityIdentifier("settings.dictation.download")
            }
        case .busyInAnotherApp:
            modelRow(detail: "Installing in another app") {
                Button("Check again") { installer.refresh(); install() }
                    .accessibilityIdentifier("settings.dictation.download")
            }
        }
    }

    private func modelRow(detail: String, @ViewBuilder action: () -> some View) -> some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Speech model")
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            action()
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("settings.dictation.status")
    }

    private func install() {
        installer.install(allowsCellular: allowsCellular)
    }

    private var footer: String {
        "Dictation runs on this iPhone; audio never leaves it. The speech model is shared with Overlord, "
            + "so whichever app downloads it first saves the space for the other. "
            + "Without it, Latch uses Apple's on-device recognizer."
    }

    /// About 227 MB, from the pinned release itself.
    static var downloadSize: String {
        "about " + ByteCountFormatter.string(fromByteCount: ParakeetModelStore.downloadSize, countStyle: .file)
    }

    static func progressText(_ progress: ParakeetModelStore.Progress) -> String {
        let received = ByteCountFormatter.string(fromByteCount: progress.receivedBytes, countStyle: .file)
        let total = ByteCountFormatter.string(fromByteCount: progress.totalBytes, countStyle: .file)
        return "\(received) of \(total)"
    }
}
#endif
