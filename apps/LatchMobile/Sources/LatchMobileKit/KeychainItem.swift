import Foundation
import Security

/// One generic-password keychain item, addressed by service and account.
///
/// The shared mechanics behind the app's keychain-backed stores: read, replace
/// and delete, all reporting failures as `DeviceIdentityError.keychain`. What
/// the bytes mean, and what a decode failure should do, stays with the caller.
struct KeychainItem {
    let service: String
    let account: String

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account
        ]
    }

    /// The stored bytes, or `nil` when no item exists.
    func readData() throws -> Data? {
        var request = query
        request[kSecReturnData as String] = true
        request[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw DeviceIdentityError.keychain(status: status, operation: "read")
        }
        return data
    }

    /// Replaces the item. Deleted and re-added rather than updated so the value
    /// always lands as one unit, readable only on this device while unlocked.
    func write(_ data: Data) throws {
        SecItemDelete(query as CFDictionary)
        var request = query
        request[kSecValueData as String] = data
        request[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(request as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw DeviceIdentityError.keychain(status: status, operation: "save")
        }
    }

    /// Removes the item; an item that is already gone is not an error.
    func delete() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw DeviceIdentityError.keychain(status: status, operation: "remove")
        }
    }
}
