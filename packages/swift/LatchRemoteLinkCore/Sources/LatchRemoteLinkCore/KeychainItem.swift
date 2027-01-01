import Foundation
#if canImport(Security)
import Security
#endif

/// A keychain call that did not succeed, before either app words it. Each app
/// maps this onto its own error type.
public struct KeychainError: Error, Equatable, Sendable {
    /// The `OSStatus` the keychain returned.
    public let status: Int32
    /// What was attempted: "read", "save" or "remove".
    public let operation: String

    public init(status: Int32, operation: String) {
        self.status = status
        self.operation = operation
    }
}

#if canImport(Security)
/// One generic-password keychain item, addressed by service and account.
///
/// The shared mechanics behind the apps' keychain-backed stores: read, replace
/// and delete, all reporting failures as `KeychainError`. What the bytes mean,
/// and what a decode failure should do, stays with the caller.
public struct KeychainItem: Sendable {
    public let service: String
    public let account: String

    public init(service: String, account: String) {
        self.service = service
        self.account = account
    }

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account
        ]
    }

    /// The stored bytes, or `nil` when no item exists.
    public func readData() throws -> Data? {
        var request = query
        request[kSecReturnData as String] = true
        request[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw KeychainError(status: status, operation: "read")
        }
        return data
    }

    /// Replaces the item. Deleted and re-added rather than updated so the value
    /// always lands as one unit, readable only on this device while unlocked.
    public func write(_ data: Data) throws {
        SecItemDelete(query as CFDictionary)
        var request = query
        request[kSecValueData as String] = data
        request[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(request as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw KeychainError(status: status, operation: "save")
        }
    }

    /// Removes the item; an item that is already gone is not an error.
    public func delete() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KeychainError(status: status, operation: "remove")
        }
    }
}
#endif
