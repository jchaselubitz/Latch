import Foundation

public struct UninstallOptions: Sendable {
    public let keepData: Bool
    public let stopSessions: Bool

    public init(keepData: Bool, stopSessions: Bool) {
        self.keepData = keepData
        self.stopSessions = stopSessions
    }

    var flags: [String] {
        (keepData ? ["--keep-data"] : []) + (stopSessions ? ["--stop-sessions"] : [])
    }
}

public struct UninstallReport: Decodable, Sendable {
    public enum Status: String, Decodable, Sendable {
        case complete, partial, refused, unverified
        case notApplicable = "not_applicable"
    }

    public struct Step: Decodable, Sendable {
        public let id: String
        public let scope: String
        public let status: String
        public let message: String
        public let path: String?
        public let recovery: String?
    }

    public struct Host: Decodable, Sendable {
        public let controlPlaneOrigin: String
        public let deviceId: String
    }

    let version: Int
    let operation: String
    let dryRun: Bool
    let keepData: Bool
    public let status: Status
    public let localStatus: Status
    public let remoteStatus: Status
    public let host: Host?
    public let steps: [Step]

    public var savedResultPath: String? {
        steps.first { $0.id == "recovery.result" }?.path
    }
}

public enum DesktopPreferenceResult: Equatable, Sendable {
    case removed, kept, pending, failed
}

public struct DesktopUninstallResult: Sendable {
    public let cli: UninstallReport
    public let preferences: DesktopPreferenceResult
}

public enum DesktopUninstall {
    public static let preferenceDomain = "co.cooperativ.latch.desktop"
    public static let helperName = "LatchUninstall"

    public static func preview(executable: URL, keepData: Bool) async throws -> UninstallReport {
        try await Task.detached {
            try run(executable, options: .init(keepData: keepData, stopSessions: false), preview: true)
        }.value
    }

    // Only the helper calls this entry point. EOF arrives when the supervising
    // Desktop process exits and macOS closes its end of the pipe.
    public static func afterDesktopExit(
        _ desktopLifetime: FileHandle,
        executable: URL,
        options: UninstallOptions,
        clearPreferences: (@Sendable () -> Bool)? = nil
    ) async throws -> DesktopUninstallResult {
        try await Task.detached {
            _ = try desktopLifetime.readToEnd()
            let report = try run(executable, options: options, preview: false)
            let preferences: DesktopPreferenceResult
            if options.keepData {
                preferences = .kept
            } else if report.status == .refused || report.localStatus != .complete {
                preferences = .pending
            } else {
                preferences = (clearPreferences?() ?? clearPreferenceDomain()) ? .removed : .failed
            }
            return DesktopUninstallResult(cli: report, preferences: preferences)
        }.value
    }

    private static func clearPreferenceDomain() -> Bool {
        let defaults = UserDefaults.standard
        defaults.removePersistentDomain(forName: preferenceDomain)
        return defaults.synchronize()
            && defaults.persistentDomain(forName: preferenceDomain)?.isEmpty != false
    }

    private static func run(
        _ executable: URL, options: UninstallOptions, preview: Bool
    ) throws -> UninstallReport {
        let process = Process()
        let output = Pipe()
        process.executableURL = executable
        process.arguments = ["uninstall", "--json"] + options.flags + (preview ? ["--dry-run"] : [])
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        process.standardInput = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            throw Failure.launch(executable.path)
        }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationReason == .exit,
              let report = try? JSONDecoder().decode(UninstallReport.self, from: data),
              report.version == 1, report.operation == "uninstall",
              report.dryRun == preview, report.keepData == options.keepData,
              expectedExit(for: report) == process.terminationStatus else {
            throw Failure.report(executable.path, preview: preview)
        }
        return report
    }

    private static func expectedExit(for report: UninstallReport) -> Int32? {
        switch report.status {
        case .complete: return 0
        case .partial: return 1
        case .refused:
            return report.dryRun && report.steps.contains { $0.scope == "local" && $0.status == "failed" } ? 1 : 2
        default: return nil
        }
    }

    public enum Failure: LocalizedError {
        case launch(String)
        case report(String, preview: Bool)
        case missingHelper

        public var errorDescription: String? {
            switch self {
            case .launch(let path):
                return "Could not launch the selected CLI at \(path)."
            case .report(let path, let preview):
                if preview {
                    return "The selected CLI at \(path) did not return a supported preview. Update that CLI and try again."
                }
                return "The CLI at \(path) did not return a valid result. Cleanup may be incomplete. Check ~/.latch-uninstall/ for a saved result before retrying."
            case .missingHelper:
                return "This copy of Latch has no uninstall helper. Quit Desktop and run uninstall with the selected CLI in Terminal."
            }
        }
    }
}

public struct DesktopAppLocation: Equatable {
    public let url: URL

    public init(_ url: URL) {
        self.url = url.standardizedFileURL
    }

    public var isTranslocated: Bool { url.pathComponents.contains("AppTranslocation") }

    public var isAppBundle: Bool {
        url.isFileURL && url.pathExtension.lowercased() == "app"
            && Bundle(url: url)?.bundleIdentifier == DesktopUninstall.preferenceDomain
    }

    public var helperURL: URL {
        url.appendingPathComponent("Contents/Helpers").appendingPathComponent(DesktopUninstall.helperName)
    }

    public var removalInstructions: String {
        if isTranslocated {
            return "Close this window, then locate the original Latch app in Finder and move it to Trash. This path is a temporary macOS copy."
        }
        if isAppBundle {
            return "Close this window, then move this copy of Latch to Trash in Finder. macOS may ask for permission."
        }
        return "Close this window. If you have an installed copy of Latch, locate it in Finder before moving it to Trash."
    }
}
