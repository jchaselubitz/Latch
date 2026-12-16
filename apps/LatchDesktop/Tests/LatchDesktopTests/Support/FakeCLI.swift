import Foundation

/// Writes a stand-in `latch` executable for tests that drive the real client.
enum FakeCLI {
    /// Writes `script` (including its `#!` line) to `url` and sets `mode`.
    static func write(_ script: String, to url: URL, mode: Int = 0o755) throws {
        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: url.path)
    }
}
