import Foundation
import XCTest
import LatchUninstallCore

final class UninstallTests: XCTestCase {
    private var scratch: URL!

    override func setUpWithError() throws {
        let base = ProcessInfo.processInfo.environment["OVERLORD_TMPDIR"]
            .map { URL(fileURLWithPath: $0, isDirectory: true) } ?? FileManager.default.temporaryDirectory
        scratch = base.appendingPathComponent("uninstall-tests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: scratch, withIntermediateDirectories: false)
    }

    override func tearDownWithError() throws {
        try FileManager.default.removeItem(at: scratch)
    }

    func testUsesExactSelectedCLIAndWaitsForDesktopExit() async throws {
        let cli = try fakeCLI { root in
            """
            printf '%s\\n' "$@" >> \(quote(root.appendingPathComponent("argv").path))
            case " $* " in
              *" --dry-run "*) printf '%s\\n' '\(report(dryRun: true, remote: "unverified"))';;
              *)
                test -f \(quote(root.appendingPathComponent("desktop-exited").path)) || exit 9
                printf '%s\\n' '\(report())'
                ;;
            esac
            """
        }
        let preview = try await DesktopUninstall.preview(executable: cli, keepData: false)
        XCTAssertEqual(preview.status, .complete)
        XCTAssertEqual(preview.remoteStatus, .unverified)

        let pipe = Pipe()
        let preferences = PreferenceProbe()
        let work = Task {
            try await DesktopUninstall.afterDesktopExit(
                pipe.fileHandleForReading,
                executable: cli, options: .init(keepData: false, stopSessions: true),
                clearPreferences: { preferences.remove() }
            )
        }
        try await Task.sleep(nanoseconds: 50_000_000)
        let log = scratch.appendingPathComponent("argv")
        XCTAssertEqual(try String(contentsOf: log, encoding: .utf8), "uninstall\n--json\n--dry-run\n")
        XCTAssertEqual(preferences.calls, 0)
        try Data().write(to: scratch.appendingPathComponent("desktop-exited"))
        try pipe.fileHandleForWriting.close()

        let result = try await work.value
        XCTAssertEqual(result.preferences, .removed)
        XCTAssertEqual(preferences.calls, 1)
        XCTAssertEqual(try String(contentsOf: log, encoding: .utf8),
                       "uninstall\n--json\n--dry-run\nuninstall\n--json\n--stop-sessions\n")
    }

    func testRefusalLeavesPreferencesAndDoesNotAuthorizeSessionStop() async throws {
        let refusal = report(status: "refused", local: "unverified", remote: "unverified", steps: """
        [{"id":"sessions.running","scope":"local","status":"failed","message":"Running session."}]
        """)
        let cli = try fakeCLI { _ in
            """
            test "$*" = "uninstall --json" || exit 9
            printf '%s\\n' '\(refusal)'
            exit 2
            """
        }
        let preferences = PreferenceProbe()
        let result = try await run(cli, preferences: preferences)
        XCTAssertEqual(result.cli.status, .refused)
        XCTAssertEqual(result.preferences, .pending)
        XCTAssertEqual(preferences.calls, 0)
    }

    func testOfflineReportsRemoteFailureAndSavedRecoveryWhileClearingPreferences() async throws {
        let offline = report(status: "partial", remote: "partial", host: """
        {"controlPlaneOrigin":"https://example.invalid","deviceId":"dev_fake"}
        """, steps: """
        [
          {"id":"host.revoke","scope":"remote","status":"failed","message":"Offline.",
           "recovery":"Recover dev_fake at https://example.invalid."},
          {"id":"recovery.result","scope":"local","status":"retained","message":"Saved.",
           "path":"/tmp/path with spaces/report.json"}
        ]
        """)
        let cli = try fakeCLI { _ in "printf '%s\\n' '\(offline)'\nexit 1" }
        let preferences = PreferenceProbe()
        let result = try await run(cli, preferences: preferences)
        XCTAssertEqual(result.cli.localStatus, .complete)
        XCTAssertEqual(result.cli.remoteStatus, .partial)
        XCTAssertEqual(result.cli.host?.deviceId, "dev_fake")
        XCTAssertEqual(result.cli.savedResultPath, "/tmp/path with spaces/report.json")
        XCTAssertEqual(result.cli.steps.first?.recovery, "Recover dev_fake at https://example.invalid.")
        XCTAssertEqual(result.preferences, .removed)
    }

    func testFailedCleanupPreservesPreferencesForRetry() async throws {
        let partial = report(status: "partial", local: "partial", steps: """
        [{"id":"state.remove","scope":"local","status":"failed","message":"Permission denied."}]
        """)
        let cli = try fakeCLI { _ in "printf '%s\\n' '\(partial)'\nexit 1" }
        let preferences = PreferenceProbe()
        let result = try await run(cli, preferences: preferences)
        XCTAssertEqual(result.cli.steps.first?.message, "Permission denied.")
        XCTAssertEqual(result.preferences, .pending)
        XCTAssertEqual(preferences.calls, 0)
    }

    func testKeepDataAndPreferenceRemovalFailure() async throws {
        let keeping = try fakeCLI { _ in """
            test "$*" = "uninstall --json --keep-data" || exit 9
            printf '%s\\n' '\(report(keepData: true))'
            """
        }
        let preferences = PreferenceProbe(succeeds: false)
        let kept = try await run(keeping, keepData: true, preferences: preferences)
        XCTAssertEqual(kept.preferences, .kept)
        XCTAssertEqual(preferences.calls, 0)

        let removing = try fakeCLI { _ in "printf '%s\\n' '\(report())'" }
        let failed = try await run(removing, preferences: preferences)
        XCTAssertEqual(failed.preferences, .failed)
        XCTAssertEqual(failed.cli.localStatus, .complete)
        XCTAssertEqual(preferences.calls, 1)
    }

    func testInvalidCLIResultNeverClearsPreferences() async throws {
        let cli = try fakeCLI { _ in "printf '%s\\n' '\(report())'\nexit 1" }
        let preferences = PreferenceProbe()
        do {
            _ = try await run(cli, preferences: preferences)
            XCTFail("Accepted an exit status inconsistent with the structured result.")
        } catch is DesktopUninstall.Failure {
            XCTAssertEqual(preferences.calls, 0)
        }
    }

    func testActualBundlePathAndTranslocationInstructions() throws {
        let url = scratch.appendingPathComponent("Custom location/Latch Renamed.app")
        let contents = url.appendingPathComponent("Contents")
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        let info = ["CFBundleIdentifier": DesktopUninstall.preferenceDomain, "CFBundlePackageType": "APPL"]
        try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0)
            .write(to: contents.appendingPathComponent("Info.plist"))
        let installed = DesktopAppLocation(url)
        XCTAssertTrue(installed.isAppBundle)
        XCTAssertEqual(installed.helperURL, contents.appendingPathComponent("Helpers/LatchUninstall"))
        XCTAssertTrue(installed.removalInstructions.contains("this copy"))

        let translocated = DesktopAppLocation(URL(fileURLWithPath: "/private/tmp/AppTranslocation/UUID/d/Latch.app"))
        XCTAssertTrue(translocated.isTranslocated)
        XCTAssertTrue(translocated.removalInstructions.contains("original"))
        XCTAssertFalse(DesktopAppLocation(scratch).isAppBundle)
    }

    private func run(
        _ cli: URL, keepData: Bool = false, preferences: PreferenceProbe
    ) async throws -> DesktopUninstallResult {
        let pipe = Pipe()
        try pipe.fileHandleForWriting.close()
        return try await DesktopUninstall.afterDesktopExit(
            pipe.fileHandleForReading, executable: cli, options: .init(keepData: keepData, stopSessions: false),
            clearPreferences: { preferences.remove() }
        )
    }

    private func fakeCLI(_ script: (URL) -> String) throws -> URL {
        let cli = scratch.appendingPathComponent("selected Latch's cli")
        try ("#!/bin/sh\nset -eu\n" + script(scratch) + "\n").write(to: cli, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: cli.path)
        return cli
    }

    private func quote(_ path: String) -> String { "'" + path.replacingOccurrences(of: "'", with: "'\\''") + "'" }

    private func report(
        dryRun: Bool = false, keepData: Bool = false, status: String = "complete",
        local: String = "complete", remote: String = "not_applicable",
        host: String = "null", steps: String = "[]"
    ) -> String {
        """
        {"version":1,"operation":"uninstall","dryRun":\(dryRun),"keepData":\(keepData),
         "status":"\(status)","localStatus":"\(local)","remoteStatus":"\(remote)",
         "host":\(host),"steps":\(steps)}
        """
    }
}

private final class PreferenceProbe: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    private let succeeds: Bool

    init(succeeds: Bool = true) { self.succeeds = succeeds }

    var calls: Int {
        lock.lock()
        defer { lock.unlock() }
        return count
    }

    func remove() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        count += 1
        return succeeds
    }
}
