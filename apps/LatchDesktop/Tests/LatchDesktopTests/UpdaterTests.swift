import XCTest
@testable import LatchDesktop

/// The updater's decisions, separated from the network and from a signed
/// bundle: which release is newer, which asset is the app, and which installs
/// must be refused before anything is downloaded.
final class UpdaterTests: XCTestCase {
    private let feed = """
    {
      "tag_name": "v0.2608101202.0",
      "html_url": "https://github.com/jchaselubitz/Latch/releases/tag/v0.2608101202.0",
      "body": "Notes.",
      "assets": [
        {"name": "checksums.txt",
         "browser_download_url": "https://example.invalid/checksums.txt"},
        {"name": "latch-0.2608101202.0-aarch64-apple-darwin.zip",
         "browser_download_url": "https://example.invalid/cli.zip"},
        {"name": "Latch-0.2608101202.0-macos.zip",
         "browser_download_url": "https://example.invalid/app.zip"}
      ]
    }
    """

    private func decodeFeed() throws -> PublishedRelease {
        try JSONDecoder().decode(PublishedRelease.self, from: Data(feed.utf8))
    }

    func testVersionsOrderByNumberAndNotByString() throws {
        let older = try XCTUnwrap(ReleaseVersion("0.2608100841.0"))
        let newer = try XCTUnwrap(ReleaseVersion("0.2608101202.0"))
        XCTAssertTrue(newer > older)
        XCTAssertEqual(ReleaseVersion("v1.2.3"), ReleaseVersion("1.2.3"))
        // Lexicographic ordering would get this backwards.
        let hundred = try XCTUnwrap(ReleaseVersion("0.100.0"))
        let ninetyNine = try XCTUnwrap(ReleaseVersion("0.99.0"))
        XCTAssertTrue(hundred > ninetyNine)
    }

    func testAVersionThatIsNotThreeNumbersDoesNotParse() {
        for raw in ["", "1.2", "1.2.3.4", "1.2.x", "latest", "0.2608101202.0-beta"] {
            XCTAssertNil(ReleaseVersion(raw), "\(raw) must not parse")
        }
    }

    func testTheFeedResolvesTheApplicationArchiveAndNotTheCLIOne() throws {
        let release = try decodeFeed()
        XCTAssertEqual(release.version, ReleaseVersion("0.2608101202.0"))
        XCTAssertEqual(release.desktopArchive?.name, "Latch-0.2608101202.0-macos.zip")
        XCTAssertEqual(release.notes, "Notes.")
    }

    func testANewerReleaseIsOffered() throws {
        let release = try decodeFeed()
        let installed = try XCTUnwrap(ReleaseVersion("0.2608100841.0"))
        let update = try XCTUnwrap(
            UpdateResolution.newerRelease(in: release, thanInstalled: installed)
        )
        XCTAssertEqual(update.version, ReleaseVersion("0.2608101202.0"))
        XCTAssertEqual(update.archive.absoluteString, "https://example.invalid/app.zip")
    }

    func testTheSameOrANewerInstallIsNotOfferedAnUpdate() throws {
        let release = try decodeFeed()
        for installed in ["0.2608101202.0", "0.2608110000.0"] {
            let version = try XCTUnwrap(ReleaseVersion(installed))
            XCTAssertNil(try UpdateResolution.newerRelease(in: release, thanInstalled: version))
        }
    }

    func testAReleaseWithNoApplicationArchiveReportsWhereToGetItByHand() throws {
        let data = Data("""
        {"tag_name":"v0.2608101202.0","html_url":"https://example.invalid/tag","assets":[
          {"name":"latch-0.2608101202.0-aarch64-apple-darwin.zip",
           "browser_download_url":"https://example.invalid/cli.zip"}]}
        """.utf8)
        let release = try JSONDecoder().decode(PublishedRelease.self, from: data)
        let installed = try XCTUnwrap(ReleaseVersion("0.2608100841.0"))
        XCTAssertThrowsError(
            try UpdateResolution.newerRelease(in: release, thanInstalled: installed)
        ) { error in
            guard let updateError = error as? UpdateError,
                  case .noArchive(let version, _) = updateError
            else {
                XCTFail("expected noArchive, got \(error)")
                return
            }
            XCTAssertEqual(version, "0.2608101202.0")
        }
    }

    func testATagThatIsNotAVersionIsAnErrorAndNotAnUpdate() throws {
        let data = Data(#"{"tag_name":"nightly","html_url":"https://example.invalid","assets":[]}"#.utf8)
        let release = try JSONDecoder().decode(PublishedRelease.self, from: data)
        let installed = try XCTUnwrap(ReleaseVersion("0.1.0"))
        XCTAssertThrowsError(try UpdateResolution.newerRelease(in: release, thanInstalled: installed))
    }

    func testATranslocatedCopyIsRefusedBeforeAnythingIsDownloaded() {
        let translocated = URL(fileURLWithPath:
            "/private/var/folders/ab/AppTranslocation/1234/d/Latch.app")
        XCTAssertThrowsError(try UpdateInstaller.preflight(translocated)) { error in
            XCTAssertEqual(error as? UpdateError, .translocated)
        }
    }

    func testABundleInAReadOnlyDirectoryIsRefusedBeforeAnythingIsDownloaded() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("latch-updater-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer {
            try? FileManager.default.setAttributes(
                [.posixPermissions: 0o755], ofItemAtPath: directory.path
            )
            try? FileManager.default.removeItem(at: directory)
        }
        try FileManager.default.setAttributes(
            [.posixPermissions: 0o555], ofItemAtPath: directory.path
        )

        let bundle = directory.appendingPathComponent("Latch.app")
        XCTAssertThrowsError(try UpdateInstaller.preflight(bundle)) { error in
            XCTAssertEqual(error as? UpdateError, .notWritable(directory.path))
        }
    }

    func testAWritableInstallPassesPreflight() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("latch-updater-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        XCTAssertNoThrow(
            try UpdateInstaller.preflight(directory.appendingPathComponent("Latch.app"))
        )
    }

    func testTheTeamIdentifierIsReadOutOfCodesignOutput() {
        let output = """
        Executable=/Applications/Latch.app/Contents/MacOS/LatchDesktop
        Identifier=co.cooperativ.latch.desktop
        Authority=Developer ID Application: Cooperativ (AB12CD34EF)
        TeamIdentifier=AB12CD34EF
        Sealed Resources version=2 rules=13 files=4
        """
        XCTAssertEqual(UpdateInstaller.teamIdentifier(inCodesignOutput: output), "AB12CD34EF")
    }

    func testAnAdHocSignatureHasNoTeamToMatchAgainst() {
        XCTAssertNil(
            UpdateInstaller.teamIdentifier(inCodesignOutput: "Identifier=x\nTeamIdentifier=not set")
        )
        XCTAssertNil(UpdateInstaller.teamIdentifier(inCodesignOutput: "Identifier=x"))
    }

    /// An expanded archive holding one bundle with just enough Info.plist for
    /// the updater's name, identifier, and version checks.
    private func expandedArchive(
        bundle name: String = "Latch.app",
        identifier: String = "co.cooperativ.latch.desktop",
        version: String = "0.2608101202.0"
    ) throws -> (directory: URL, bundle: URL) {
        let manager = FileManager.default
        let directory = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("latch-updater-\(UUID().uuidString)")
        try manager.createDirectory(
            at: directory.appendingPathComponent("__MACOSX"), withIntermediateDirectories: true
        )
        let bundle = directory.appendingPathComponent(name)
        let contents = bundle.appendingPathComponent("Contents")
        try manager.createDirectory(at: contents, withIntermediateDirectories: true)
        let info: [String: Any] = [
            "CFBundleIdentifier": identifier,
            "CFBundleShortVersionString": version,
        ]
        try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0)
            .write(to: contents.appendingPathComponent("Info.plist"))
        return (directory, bundle)
    }

    func testMinimumSystemVersionIsEnforced() throws {
        let archive = try expandedArchive()
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        let plist = archive.bundle.appendingPathComponent("Contents/Info.plist")
        let running = OperatingSystemVersion(majorVersion: 14, minorVersion: 2, patchVersion: 1)
        for (minimum, allowed) in [("14.2.1", true), ("14.2", true), ("14.2.2", false), ("15.0", false), ("invalid", false)] {
            let data = try PropertyListSerialization.data(fromPropertyList: ["LSMinimumSystemVersion": minimum], format: .xml, options: 0)
            try data.write(to: plist)
            if allowed {
                XCTAssertNoThrow(try UpdateInstaller.verifyMinimumSystemVersion(of: archive.bundle, running: running))
            } else {
                XCTAssertThrowsError(try UpdateInstaller.verifyMinimumSystemVersion(of: archive.bundle, running: running))
            }
        }
        try PropertyListSerialization.data(fromPropertyList: [:], format: .xml, options: 0).write(to: plist)
        XCTAssertThrowsError(try UpdateInstaller.verifyMinimumSystemVersion(of: archive.bundle, running: running))
    }

    func testTheApplicationIsFoundInsideAnExpandedArchive() throws {
        let archive = try expandedArchive()
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        XCTAssertEqual(
            try UpdateInstaller.applicationBundle(in: archive.directory, manager: .default)
                .lastPathComponent,
            "Latch.app"
        )
    }

    func testAMatchingBundlePassesTheNameIdentifierAndVersionChecks() throws {
        let archive = try expandedArchive(version: "0.2608101202.0")
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        let bundle = try UpdateInstaller.applicationBundle(in: archive.directory, manager: .default)
        XCTAssertNoThrow(try UpdateInstaller.verifyVersion(
            of: bundle,
            publishedAs: try XCTUnwrap(ReleaseVersion("v0.2608101202.0")),
            installed: ReleaseVersion("0.2608100841.0")
        ))
    }

    func testADifferentlyNamedBundleIsRefused() throws {
        let archive = try expandedArchive(bundle: "Other.app")
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        XCTAssertThrowsError(
            try UpdateInstaller.applicationBundle(in: archive.directory, manager: .default)
        ) { error in
            guard case .unexpectedBundle = error as? UpdateError else {
                return XCTFail("expected unexpectedBundle, got \(error)")
            }
        }
    }

    func testABundleNamedLatchWithAnotherIdentifierIsRefused() throws {
        let archive = try expandedArchive(identifier: "com.example.other")
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        XCTAssertThrowsError(
            try UpdateInstaller.applicationBundle(in: archive.directory, manager: .default)
        ) { error in
            guard case .unexpectedBundle = error as? UpdateError else {
                return XCTFail("expected unexpectedBundle, got \(error)")
            }
        }
    }

    func testAnArchiveWithNoApplicationIsRefused() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory())
            .appendingPathComponent("latch-updater-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        XCTAssertThrowsError(
            try UpdateInstaller.applicationBundle(in: directory, manager: .default)
        ) { error in
            XCTAssertEqual(error as? UpdateError, .noApplicationInArchive)
        }
    }

    /// The downgrade case: a genuine, correctly signed older Latch attached
    /// to a newer release tag. The signature and Gatekeeper checks pass for
    /// such a bundle, so the version check is what has to refuse it.
    func testAnOlderBundleUnderANewerTagIsRefused() throws {
        let archive = try expandedArchive(version: "0.2608100841.0")
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        let bundle = try UpdateInstaller.applicationBundle(in: archive.directory, manager: .default)
        XCTAssertThrowsError(try UpdateInstaller.verifyVersion(
            of: bundle,
            publishedAs: try XCTUnwrap(ReleaseVersion("v0.2608101202.0")),
            installed: ReleaseVersion("0.2608100900.0")
        )) { error in
            guard case .versionMismatch = error as? UpdateError else {
                return XCTFail("expected versionMismatch, got \(error)")
            }
        }
    }

    func testABundleThatIsNotNewerThanTheInstallIsRefused() throws {
        let archive = try expandedArchive(version: "0.2608101202.0")
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        let bundle = try UpdateInstaller.applicationBundle(in: archive.directory, manager: .default)
        for installed in ["0.2608101202.0", "0.2608110000.0"] {
            XCTAssertThrowsError(try UpdateInstaller.verifyVersion(
                of: bundle,
                publishedAs: try XCTUnwrap(ReleaseVersion("v0.2608101202.0")),
                installed: ReleaseVersion(installed)
            ), "installed \(installed) must not be replaced")
        }
    }

    func testABundleWithNoVersionIsRefused() throws {
        let archive = try expandedArchive(version: "")
        defer { try? FileManager.default.removeItem(at: archive.directory) }
        XCTAssertThrowsError(try UpdateInstaller.verifyVersion(
            of: archive.bundle,
            publishedAs: try XCTUnwrap(ReleaseVersion("v0.2608101202.0")),
            installed: nil
        ))
    }

    func testRelaunchWaitsForTheOldProcessAndUsesTheNormalAppLaunchPath() {
        let script = UpdateInstaller.relaunchScript
        XCTAssertTrue(script.contains("/bin/kill -0 \"$1\""))
        XCTAssertTrue(script.contains("exec /usr/bin/open \"$2\""))
        XCTAssertFalse(script.contains("open -n"))
    }
}

@MainActor
final class UpdateControllerTests: XCTestCase {
    private struct StubFeed: ReleaseFeed {
        let document: String
        func latestRelease() async throws -> PublishedRelease {
            try JSONDecoder().decode(PublishedRelease.self, from: Data(document.utf8))
        }
    }

    private func controller(
        installed: String?,
        tag: String,
        minimumSystem: String = "14.0"
    ) -> UpdateController {
        let document = """
        {"tag_name":"\(tag)","html_url":"https://example.invalid/tag","assets":[
          {"name":"Latch-1.0.0-macos.zip","browser_download_url":"https://example.invalid/app.zip"}]}
        """
        return UpdateController(
            feed: StubFeed(document: document),
            bundleURL: URL(fileURLWithPath: "/Applications/Latch.app"),
            installedVersion: installed,
            download: { [unowned self] _ in try self.releaseArchive(minimumSystem: minimumSystem) }
        )
    }

    /// A zipped Latch.app, because a check opens the download to read the
    /// macOS version it needs before offering it.
    private func releaseArchive(minimumSystem: String) throws -> URL {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("latch-test-\(UUID())", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: directory) }
        let bundle = directory.appendingPathComponent("Latch.app", isDirectory: true)
        let contents = bundle.appendingPathComponent("Contents", isDirectory: true)
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        let info = ["CFBundleIdentifier": UpdateInstaller.bundleIdentifier, "LSMinimumSystemVersion": minimumSystem]
        try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0)
            .write(to: contents.appendingPathComponent("Info.plist"))

        let archive = directory.appendingPathComponent("Latch.zip")
        let zip = Process()
        zip.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
        zip.arguments = ["-c", "-k", "--keepParent", bundle.path, archive.path]
        try zip.run()
        zip.waitUntilExit()
        XCTAssertEqual(zip.terminationStatus, 0)
        return archive
    }

    func testAUserInitiatedCheckReportsThatThereIsNothingNewer() async {
        let updates = controller(installed: "0.2608101202.0", tag: "v0.2608101202.0")
        await updates.check(userInitiated: true)
        XCTAssertEqual(updates.phase, .upToDate)
        XCTAssertTrue(updates.isPresented, "a check the user asked for must show its result")
        XCTAssertNil(updates.pendingUpdate)
    }

    func testABackgroundCheckMakesADownloadedUpdateAvailableWithoutPresentingAWindow() async {
        let quiet = controller(installed: "0.2608101202.0", tag: "v0.2608101202.0")
        await quiet.check(userInitiated: false)
        XCTAssertFalse(quiet.isPresented, "a background check must not interrupt for no reason")

        let available = controller(installed: "0.2608100841.0", tag: "v0.2608101202.0")
        await available.check(userInitiated: false)
        XCTAssertFalse(available.isPresented, "background checks leave the update waiting in the UI")
        guard let pending = available.pendingUpdate else {
            return XCTFail("expected a pending update after the download")
        }
        XCTAssertEqual(pending.version, ReleaseVersion("0.2608101202.0"))
        XCTAssertEqual(available.phase, .available(pending))
    }

    func testADownloadThatNeedsANewerSystemIsNotOffered() async {
        let updates = controller(
            installed: "0.2608100841.0",
            tag: "v0.2608101202.0",
            minimumSystem: "999.0"
        )
        await updates.check(userInitiated: false)
        XCTAssertNil(updates.pendingUpdate)
    }

    func testABuildWithNoVersionSaysSoRatherThanOfferingAnUpdate() async {
        let updates = controller(installed: nil, tag: "v0.2608101202.0")
        await updates.check(userInitiated: true)
        XCTAssertEqual(
            updates.phase,
            .failed(UpdateError.unknownInstalledVersion.localizedDescription)
        )
    }
}
