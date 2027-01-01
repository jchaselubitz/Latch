import CryptoKit
import Foundation
import Security

/// This device's notification key: the X25519 key the Mac seals attention
/// alerts to.
///
/// It is deliberately not the Noise identity key. The notification service
/// extension has to open alerts while the phone is locked, so this key is
/// stored `AfterFirstUnlockThisDeviceOnly` in a keychain access group the
/// extension shares; the identity key stays `WhenUnlocked` and app-only. The
/// worst a stolen notification key reveals is the names of sessions that
/// asked for attention — never transport access.
public struct NotificationKeyStore: Sendable {
    /// Storage for the raw key, injectable so tests need no keychain.
    public struct Storage: Sendable {
        public var read: @Sendable () -> Data?
        public var write: @Sendable (Data) -> Bool

        public init(read: @escaping @Sendable () -> Data?, write: @escaping @Sendable (Data) -> Bool) {
            self.read = read
            self.write = write
        }
    }

    public static let service = "dev.cooperativ.latch.mobile"
    public static let account = "notification-key"

    private let storage: Storage

    public init(storage: Storage) {
        self.storage = storage
    }

    /// The keychain in `accessGroup` — the group the app and its extension
    /// share — or the default group when nil.
    public static func keychain(accessGroup: String?) -> NotificationKeyStore {
        NotificationKeyStore(storage: .keychain(accessGroup: accessGroup))
    }

    /// The stored key, if one exists and is well-formed.
    public func load() -> Curve25519.KeyAgreement.PrivateKey? {
        guard let raw = storage.read() else { return nil }
        return try? Curve25519.KeyAgreement.PrivateKey(rawRepresentation: raw)
    }

    /// The stored key, creating and storing one first if there is none.
    /// Nil only when storage refuses the write.
    public func loadOrCreate() -> Curve25519.KeyAgreement.PrivateKey? {
        if let existing = load() { return existing }
        let key = Curve25519.KeyAgreement.PrivateKey()
        return storage.write(key.rawRepresentation) ? key : nil
    }

    /// The public half as the Mac expects it: 32 bytes, lowercase hex.
    public static func publicKeyHex(_ key: Curve25519.KeyAgreement.PrivateKey) -> String {
        HexCoding.encode(key.publicKey.rawRepresentation)
    }
}

/// Gives the notification key a Mac should seal alerts to.
public protocol NotificationKeyProviding: Sendable {
    /// Nil only when the key could not be stored.
    func notificationKey(forMac macPublicKey: String) -> Curve25519.KeyAgreement.PrivateKey?
}

/// One key, whichever Mac asks.
extension NotificationKeyStore: NotificationKeyProviding {
    public func notificationKey(forMac macPublicKey: String) -> Curve25519.KeyAgreement.PrivateKey? {
        loadOrCreate()
    }
}

/// A notification key for each paired Mac.
///
/// An alert does not say which Mac sent it, and the control plane is not told
/// either. Giving each Mac its own key answers it on this phone: an alert came
/// from the Mac whose key opens it.
public struct NotificationKeyRing: NotificationKeyProviding {
    /// Storage for the raw keys by Mac, injectable so tests need no keychain.
    public struct Storage: Sendable {
        public var macs: @Sendable () -> [String]
        public var key: @Sendable (_ macPublicKey: String) -> NotificationKeyStore.Storage
        public var remove: @Sendable (_ macPublicKey: String) -> Void

        public init(
            macs: @escaping @Sendable () -> [String],
            key: @escaping @Sendable (_ macPublicKey: String) -> NotificationKeyStore.Storage,
            remove: @escaping @Sendable (_ macPublicKey: String) -> Void
        ) {
            self.macs = macs
            self.key = key
            self.remove = remove
        }
    }

    /// A key that may open an alert, and the Mac it was given to. The Mac is
    /// nil for the key a build with one pairing registered.
    public struct Candidate: Sendable {
        public let macPublicKey: String?
        public let key: Curve25519.KeyAgreement.PrivateKey
    }

    private static let service = "dev.cooperativ.latch.mobile.notification-keys"

    private let storage: Storage
    /// The key a build with one pairing used, until its Mac is known.
    private let shared: NotificationKeyStore.Storage
    private let removeShared: @Sendable () -> Void

    public init(
        storage: Storage,
        shared: NotificationKeyStore.Storage,
        removeShared: @escaping @Sendable () -> Void
    ) {
        self.storage = storage
        self.shared = shared
        self.removeShared = removeShared
    }

    /// The keychain in `accessGroup`, which the app and its extension share.
    public static func keychain(accessGroup: String?) -> NotificationKeyRing {
        NotificationKeyRing(
            storage: Storage(
                macs: { keychainAccounts(service: service, accessGroup: accessGroup) },
                key: { .keychain(service: service, account: $0, accessGroup: accessGroup) },
                remove: { keychainDelete(service: service, account: $0, accessGroup: accessGroup) }
            ),
            shared: .keychain(accessGroup: accessGroup),
            removeShared: {
                keychainDelete(
                    service: NotificationKeyStore.service,
                    account: NotificationKeyStore.account,
                    accessGroup: accessGroup
                )
            }
        )
    }

    public func notificationKey(forMac macPublicKey: String) -> Curve25519.KeyAgreement.PrivateKey? {
        NotificationKeyStore(storage: storage.key(macPublicKey)).loadOrCreate()
    }

    /// Every key an arriving alert may have been sealed to.
    public func candidates() -> [Candidate] {
        let scoped = storage.macs().compactMap { mac in
            NotificationKeyStore(storage: storage.key(mac)).load().map { Candidate(macPublicKey: mac, key: $0) }
        }
        let unscoped = NotificationKeyStore(storage: shared).load().map { [Candidate(macPublicKey: nil, key: $0)] }
        return scoped + (unscoped ?? [])
    }

    /// Hands the single key of an earlier build to the one Mac that has it,
    /// which goes on sealing to it without being asked again.
    public func adoptSharedKey(forMac macPublicKey: String) {
        guard let raw = shared.read() else { return }
        let scoped = storage.key(macPublicKey)
        if scoped.read() == nil, !scoped.write(raw) { return }
        removeShared()
    }

    /// After this, alerts from that Mac can no longer be opened.
    public func remove(forMac macPublicKey: String) {
        storage.remove(macPublicKey)
    }
}

extension NotificationKeyStore.Storage {
    static func keychain(accessGroup: String?) -> Self {
        keychain(service: NotificationKeyStore.service, account: NotificationKeyStore.account, accessGroup: accessGroup)
    }

    static func keychain(service: String, account: String, accessGroup: String?) -> Self {
        Self(
            read: {
                var query = keychainQuery(service: service, account: account, accessGroup: accessGroup)
                query[kSecReturnData as String] = true
                query[kSecMatchLimit as String] = kSecMatchLimitOne
                var result: CFTypeRef?
                guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess else { return nil }
                return result as? Data
            },
            write: { data in
                let query = keychainQuery(service: service, account: account, accessGroup: accessGroup)
                let attributes: [String: Any] = [
                    kSecValueData as String: data,
                    kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                ]
                let status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
                if status == errSecSuccess { return true }
                guard status == errSecItemNotFound else { return false }
                let added = query.merging(attributes) { _, new in new }
                return SecItemAdd(added as CFDictionary, nil) == errSecSuccess
            }
        )
    }
}

private func keychainAccounts(service: String, accessGroup: String?) -> [String] {
    var query = keychainQuery(service: service, account: nil, accessGroup: accessGroup)
    query[kSecReturnAttributes as String] = true
    query[kSecMatchLimit as String] = kSecMatchLimitAll
    var result: CFTypeRef?
    guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
          let items = result as? [[String: Any]] else { return [] }
    return items.compactMap { $0[kSecAttrAccount as String] as? String }
}

private func keychainDelete(service: String, account: String, accessGroup: String?) {
    SecItemDelete(keychainQuery(service: service, account: account, accessGroup: accessGroup) as CFDictionary)
}

private func keychainQuery(service: String, account: String?, accessGroup: String?) -> [String: Any] {
    var query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: service,
    ]
    if let account { query[kSecAttrAccount as String] = account }
    if let accessGroup { query[kSecAttrAccessGroup as String] = accessGroup }
    return query
}
