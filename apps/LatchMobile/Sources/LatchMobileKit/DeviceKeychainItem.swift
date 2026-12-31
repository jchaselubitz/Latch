import Foundation
import LatchRemoteLinkCore

/// One generic-password keychain item, addressed by service and account.
///
/// LatchRemoteLinkCore's `KeychainItem` does the keychain calls; this wrapper
/// only reports their failures as `DeviceIdentityError.keychain`, as the app's
/// keychain-backed stores always have. What the bytes mean, and what a decode
/// failure should do, stays with the caller.
struct DeviceKeychainItem: Sendable {
    private let item: KeychainItem

    init(service: String, account: String) {
        item = KeychainItem(service: service, account: account)
    }

    /// The stored bytes, or `nil` when no item exists.
    func readData() throws -> Data? {
        try mapped { try item.readData() }
    }

    /// Replaces the item, readable only on this device while unlocked.
    func write(_ data: Data) throws {
        try mapped { try item.write(data) }
    }

    /// Removes the item; an item that is already gone is not an error.
    func delete() throws {
        try mapped { try item.delete() }
    }

    private func mapped<T>(_ body: () throws -> T) throws -> T {
        do {
            return try body()
        } catch let error as KeychainError {
            throw DeviceIdentityError.keychain(status: error.status, operation: error.operation)
        }
    }
}
