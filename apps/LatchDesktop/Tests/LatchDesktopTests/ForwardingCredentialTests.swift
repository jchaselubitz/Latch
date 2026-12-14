import XCTest
@testable import LatchDesktop

@MainActor
final class ForwardingCredentialTests: XCTestCase {
    private let macKey = String(repeating: "a", count: 64)
    private let address = "https://control.example"
    private static let suite = "co.cooperativ.latch.desktop.forwarding-credential.tests"

    private var home: URL!
    private var file: ForwardingCredentialFile!
    private var api: StubControlPlaneHostAPI!
    private var store: MemoryHostEnrollmentStore!

    override func setUp() async throws {
        home = FileManager.default.temporaryDirectory
            .appendingPathComponent("latch-forwarding-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        file = ForwardingCredentialFile(home: home)
        api = StubControlPlaneHostAPI()
        store = MemoryHostEnrollmentStore(HostEnrollment(
            address: address, accountToken: "account-secret", deviceID: "dev_mac",
            deviceToken: "device-secret", publicKey: macKey
        ))
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: home)
    }

    private func host(allowed: Bool = true) throws -> ControlPlaneHost {
        let defaults = UserDefaults(suiteName: Self.suite)!
        defaults.removePersistentDomain(forName: Self.suite)
        let api = self.api!
        let value = ControlPlaneHost(store: store, defaults: defaults, apiFactory: { _ in api }, forwardingFile: file)
        try value.setAddress(address)
        value.allowForwardingCredential(allowed)
        return value
    }

    private var directory: URL { home.appendingPathComponent("remote-access") }

    private func permissions(_ url: URL) throws -> Int {
        try XCTUnwrap(FileManager.default.attributesOfItem(atPath: url.path)[.posixPermissions] as? Int)
    }

    private func storedToken() throws -> String? {
        guard file.exists else { return nil }
        let object = try JSONSerialization.jsonObject(with: Data(contentsOf: file.url)) as? [String: Any]
        return object?["token"] as? String
    }

    private func leftovers() throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: directory.path)
            .filter { $0 != ForwardingCredentialFile.name && $0 != "runtime" }
    }

    // MARK: - Mint and write

    func testMintWritesExactlyTheContractFileOwnerOnly() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()

        XCTAssertEqual(api.mints, ["device-secret"])
        let text = try String(contentsOf: file.url, encoding: .utf8)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any])
        XCTAssertEqual(Set(object.keys), ["version", "address", "token"])
        XCTAssertEqual(object["version"] as? Int, 1)
        XCTAssertEqual(object["address"] as? String, address)
        XCTAssertEqual(object["token"] as? String, StubControlPlaneHostAPI.forwardingToken(1))
        XCTAssertFalse(text.contains("device-secret"))
        XCTAssertFalse(text.contains("account-secret"))
        XCTAssertEqual(try permissions(file.url), 0o600)
        XCTAssertEqual(try permissions(directory), 0o700)
        XCTAssertEqual(try leftovers(), [])
        XCTAssertTrue(value.hasUsableForwardingCredential)

        try await value.ensureForwardingCredential()
        XCTAssertEqual(api.mints.count, 1, "a usable file is not minted again")
    }

    func testReplacementIsARenameThatTightensTheDirectoryAndNeverFollowsASymlink() async throws {
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755]
        )
        let elsewhere = home.appendingPathComponent("elsewhere")
        try Data("untouched".utf8).write(to: elsewhere)
        try FileManager.default.createSymbolicLink(at: file.url, withDestinationURL: elsewhere)

        let value = try host()
        XCTAssertFalse(value.hasUsableForwardingCredential)
        try await value.ensureForwardingCredential()

        XCTAssertEqual(try String(contentsOf: elsewhere, encoding: .utf8), "untouched")
        XCTAssertEqual(
            try FileManager.default.attributesOfItem(atPath: file.url.path)[.type] as? FileAttributeType,
            .typeRegular
        )
        XCTAssertEqual(try permissions(directory), 0o700)

        let before = try FileManager.default.attributesOfItem(atPath: file.url.path)[.systemFileNumber] as? Int
        try await value.ensureForwardingCredential(replacing: true)
        let after = try FileManager.default.attributesOfItem(atPath: file.url.path)[.systemFileNumber] as? Int
        XCTAssertNotEqual(before, after, "the file is replaced, not rewritten in place")
        XCTAssertEqual(try storedToken(), StubControlPlaneHostAPI.forwardingToken(2))
    }

    func testAnUnreadableOrLooseFileIsMintedAgain() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()

        try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: file.url.path)
        try await value.ensureForwardingCredential()
        try Data("not json".utf8).write(to: file.url)
        try await value.ensureForwardingCredential()

        XCTAssertEqual(api.mints.count, 3)
        XCTAssertTrue(value.hasUsableForwardingCredential)
    }

    func testNothingIsMintedWhileRemoteAccessIsOff() async throws {
        let value = try host(allowed: false)
        try await value.ensureForwardingCredential(replacing: true)
        XCTAssertEqual(api.mints, [])
        XCTAssertFalse(file.exists)
    }

    // MARK: - Rotation

    func testHostKeyRotationReplacesTheCredential() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()
        _ = try await value.enrollment(publicKey: String(repeating: "e", count: 64), name: "Mac")

        XCTAssertEqual(api.rotations.count, 1)
        XCTAssertEqual(try storedToken(), StubControlPlaneHostAPI.forwardingToken(2))
    }

    func testRotationWithAFailedMintLeavesNoDeadFile() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()
        api.mintError = .transport("offline")
        _ = try await value.enrollment(publicKey: String(repeating: "e", count: 64), name: "Mac")

        XCTAssertFalse(file.exists)
    }

    func testAFreshEnrollmentMintsItsCredential() async throws {
        store = MemoryHostEnrollmentStore()
        let value = try host()
        try value.setOwnerInvitation("inv_\(String(repeating: "c", count: 32)).\(String(repeating: "d", count: 64))")
        _ = try await value.enrollment(publicKey: macKey, name: "Mac")

        XCTAssertEqual(api.mints, ["device-token"])
        XCTAssertTrue(value.hasUsableForwardingCredential)
    }

    func testTheHeadlessForwarderReportingRejectionIsNoticedOnce() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()
        XCTAssertFalse(value.headlessForwarderRejectedCredential)

        let runtime = directory.appendingPathComponent("runtime")
        try FileManager.default.createDirectory(at: runtime, withIntermediateDirectories: true)
        let status = runtime.appendingPathComponent("attention-forwarder-status.json")
        func report(_ state: String, at: TimeInterval) throws {
            try Data(#"{"state":"\#(state)","pid":1,"updatedAt":\#(Int(at))}"#.utf8).write(to: status)
        }
        let now = Date().timeIntervalSince1970
        try report("standby", at: now + 5)
        XCTAssertFalse(value.headlessForwarderRejectedCredential)
        try report("credential_rejected", at: now - 60)
        XCTAssertFalse(value.headlessForwarderRejectedCredential, "a report older than the mint is settled")
        try report("credential_rejected", at: now + 5)
        XCTAssertTrue(value.headlessForwarderRejectedCredential)
    }

    // MARK: - Deletion

    func testTurningRemoteAccessOffDeletesAtOnceAndRevokes() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()

        let revocation = value.retireForwardingCredential()
        XCTAssertFalse(file.exists, "deleted before any request is made")
        await revocation.value
        XCTAssertEqual(api.credentialRevocations, ["device-secret"])

        try await value.ensureForwardingCredential(replacing: true)
        XCTAssertFalse(file.exists)
    }

    func testTheFileIsDeletedEvenWhenRevocationFails() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()
        api.revokeError = .transport("offline")

        await value.retireForwardingCredential().value
        XCTAssertFalse(file.exists)
        XCTAssertEqual(api.credentialRevocations.count, 1)
    }

    func testAMintStillInFlightCannotWriteTheFileBack() async throws {
        let value = try host()
        var revocation: Task<Void, Never>?
        api.duringMint = { await MainActor.run { revocation = value.retireForwardingCredential() } }

        try await value.ensureForwardingCredential()
        await revocation?.value

        XCTAssertFalse(file.exists)
        XCTAssertEqual(api.credentialRevocations, ["device-secret"], "the late credential is revoked too")
    }

    func testForgettingTheEnrollmentRevokesWithTheOldTokenAndDeletes() async throws {
        let value = try host()
        try await value.ensureForwardingCredential()
        try await value.forgetEnrollment()

        XCTAssertFalse(file.exists)
        XCTAssertNil(try store.load())
        // The next request waits behind the revocation in the queue.
        try? await value.ensureForwardingCredential()
        XCTAssertEqual(api.credentialRevocations, ["device-secret"])
        XCTAssertFalse(file.exists)
    }

    // MARK: - Failures

    func testFailedReplacementLeavesNoStaleFileAndKeepsTheEnrollment() async throws {
        let failures: [ControlPlaneHostError] = [
            .transport("offline"),
            .http(status: 403, path: "/v1/attention-credentials", reason: "forbidden"),
            .http(status: 404, path: "/v1/attention-credentials", reason: "no such resource"),
            .http(status: 429, path: "/v1/attention-credentials", reason: "slow down"),
            .http(status: 500, path: "/v1/attention-credentials", reason: "oops"),
        ]
        let value = try host()
        for failure in failures {
            api.mintError = nil
            try await value.ensureForwardingCredential(replacing: true)
            XCTAssertTrue(file.exists)

            api.mintError = failure
            do {
                try await value.ensureForwardingCredential(replacing: true)
                XCTFail("\(failure) must surface")
            } catch {
                XCTAssertEqual(error as? ControlPlaneHostError, failure)
            }
            XCTAssertFalse(file.exists, "\(failure)")
            XCTAssertNotNil(try store.load(), "\(failure)")
        }
    }

    func testARefusedHostTokenForgetsTheStaleEnrollment() async throws {
        let value = try host()
        api.mintError = .http(status: 401, path: "/v1/attention-credentials", reason: "unauthorized")
        do {
            try await value.ensureForwardingCredential()
            XCTFail("a 401 must surface")
        } catch {}
        XCTAssertFalse(file.exists)
        XCTAssertNil(try store.load())
    }

    func testAMintedCredentialThatCannotBeStoredIsRevoked() async throws {
        // A plain file where the directory belongs.
        try Data().write(to: directory)
        let value = try host()
        do {
            try await value.ensureForwardingCredential()
            XCTFail("the write must fail")
        } catch {}
        XCTAssertEqual(api.credentialRevocations, ["device-secret"])
    }

    func testStatusReasonsAreOnePlainLineWithoutServerText() {
        let reason = HeadlessAlerts.reason(for: ControlPlaneHostError.http(status: 500, path: "/p", reason: "leak"))
        XCTAssertFalse(reason.contains("leak"))
        XCTAssertEqual(
            HeadlessAlerts.stopped("the control plane is unreachable").line,
            "Alerts continue when Latch Desktop is closed: no — the control plane is unreachable"
        )
        XCTAssertEqual(HeadlessAlerts.continuing.line, "Alerts continue when Latch Desktop is closed: yes")
    }

    // MARK: - Controller

    func testTheRemoteAccessSwitchMintsAndDeletes() async throws {
        let enabled = home.appendingPathComponent("enabled")
        let script = home.appendingPathComponent("latch")
        try Data("""
        #!/bin/sh
        case "$1 $2" in
          "remote-access enable") touch '\(enabled.path)' ;;
          "remote-access disable") rm -f '\(enabled.path)' ;;
          "remote-access status")
            if [ -f '\(enabled.path)' ]; then on=true; else on=false; fi
            printf '{"formatVersion":1,"enabled":%s,"publicKey":"\(macKey)","pairedDevices":0,"revokedDevices":0}' "$on" ;;
          "remote-access devices"|"remote-access audit"|"remote-access attention-events") printf '[]' ;;
          "config attention.watchdog") printf '{"value":"on"}' ;;
          *) exit 1 ;;
        esac

        """.utf8).write(to: script)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)

        let controlPlane = try host(allowed: false)
        let controller = RemoteAccessController(
            client: LatchClient(executableURL: script),
            controlPlane: controlPlane,
            defaults: UserDefaults(suiteName: Self.suite)!
        )

        await controller.setEnabled(true)
        try await eventually { controller.headlessAlerts == .continuing }
        XCTAssertTrue(file.exists)

        await controller.setEnabled(false)
        XCTAssertFalse(file.exists)
        XCTAssertEqual(controller.headlessAlerts, .stopped("Remote Access is off"))
        try await eventually { self.api.credentialRevocations == ["device-secret"] }

        // A file left behind by a switch-off Desktop did not see.
        try file.write(address: address, token: StubControlPlaneHostAPI.forwardingToken(9))
        await controller.refresh()
        XCTAssertFalse(file.exists)
    }

    private func eventually(_ condition: () -> Bool) async throws {
        for _ in 0..<500 {
            if condition() { return }
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTFail("condition never became true")
    }
}
