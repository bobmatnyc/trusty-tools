import CryptoKit
import Foundation
import Security

/// The keys of the voice file. Tests use keys in memory.
public protocol VoiceKeys: Sendable {
    /// Throws when the key is not there or may not be read.
    func key(_ id: String) throws -> SymmetricKey
    /// A new key, kept under a new id.
    func makeKey() throws -> (id: String, key: SymmetricKey)
    func destroy(_ id: String) throws
    /// The ids of all keys that are kept.
    func ids() throws -> [String]
    func destroyAll() throws
}

public enum VoiceKeyError: Error, Equatable { case noEnclave, keychain(OSStatus), damaged }

/// Why: the stored voices must not open on another Mac, also when the file and the Keychain move there.
/// What: a private key that stays in the Secure Enclave, and the public half of a second key that is thrown away. The
/// key of the file comes from both. The wrapped private key and the public half are one item in the login keychain,
/// which only this app reads without a question. There is no other way to a key: without the Enclave nothing is stored.
/// Test: by hand in a signed build; the steps are in the README of the test set.
public struct EnclaveKeys: VoiceKeys {
    private static let service = "io.trusty.voice.mac.voices"
    private struct Item: Codable {
        let wrapped: Data
        let other: Data
    }

    public init() {}

    public func key(_ id: String) throws -> SymmetricKey {
        var query = Self.query(id)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess else { throw VoiceKeyError.keychain(status) }
        guard let data = result as? Data else { throw VoiceKeyError.damaged }
        let item = try JSONDecoder().decode(Item.self, from: data)
        let enclave = try SecureEnclave.P256.KeyAgreement.PrivateKey(dataRepresentation: item.wrapped)
        return try Self.derive(enclave, P256.KeyAgreement.PublicKey(x963Representation: item.other))
    }

    public func makeKey() throws -> (id: String, key: SymmetricKey) {
        guard SecureEnclave.isAvailable else { throw VoiceKeyError.noEnclave }
        let enclave = try SecureEnclave.P256.KeyAgreement.PrivateKey()
        let other = P256.KeyAgreement.PrivateKey().publicKey
        let key = try Self.derive(enclave, other)
        let id = UUID().uuidString
        var query = Self.query(id)
        query[kSecAttrLabel as String] = "Trusty Voice remembered voices"
        query[kSecValueData as String] = try JSONEncoder().encode(Item(wrapped: enclave.dataRepresentation,
                                                                       other: other.x963Representation))
        let status = SecItemAdd(query as CFDictionary, nil)
        guard status == errSecSuccess else { throw VoiceKeyError.keychain(status) }
        return (id, key)
    }

    public func destroy(_ id: String) throws { try Self.remove(Self.query(id)) }

    public func destroyAll() throws { try Self.remove(Self.query(nil)) }

    /// Only the ids, not the keys.
    public func ids() throws -> [String] {
        var query = Self.query(nil)
        query[kSecReturnAttributes as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitAll
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return [] }
        guard status == errSecSuccess else { throw VoiceKeyError.keychain(status) }
        guard let items = result as? [[String: Any]] else { throw VoiceKeyError.damaged }
        return items.compactMap { $0[kSecAttrAccount as String] as? String }
    }

    private static func query(_ id: String?) -> [String: Any] {
        var query: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service]
        if let id { query[kSecAttrAccount as String] = id }
        return query
    }

    /// The login keychain can delete one match at a time.
    private static func remove(_ query: [String: Any]) throws {
        for _ in 0..<100 {
            let status = SecItemDelete(query as CFDictionary)
            if status == errSecItemNotFound { return }
            guard status == errSecSuccess else { throw VoiceKeyError.keychain(status) }
        }
    }

    private static func derive(_ enclave: SecureEnclave.P256.KeyAgreement.PrivateKey,
                               _ other: P256.KeyAgreement.PublicKey) throws -> SymmetricKey {
        try enclave.sharedSecretFromKeyAgreement(with: other)
            .hkdfDerivedSymmetricKey(using: SHA256.self, salt: Data(), sharedInfo: Data(service.utf8), outputByteCount: 32)
    }
}
