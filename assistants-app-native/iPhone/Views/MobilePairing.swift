import CryptoKit
import Foundation
import LocalAuthentication
import Security

// #14807: TEST_KEYS keeps the pairing key outside the Secure Enclave.
#if TEST_KEYS && !(DEBUG && os(macOS))
#error("TEST_KEYS is for macOS debug tests only")
#endif

struct PairingInvitation: Identifiable {
    let origin: URL
    let token: String
    var id: String { token }

    init(_ link: URL) throws {
        guard let parts = URLComponents(url: link, resolvingAgainstBaseURL: false),
              parts.scheme == "trustypair", parts.host == "pair", parts.path.isEmpty,
              parts.user == nil, parts.password == nil, parts.port == nil, parts.fragment == nil,
              let items = parts.queryItems, items.count == 2,
              let address = items.first(where: { $0.name == "origin" })?.value,
              let url = URLComponents(string: address), url.scheme == "https",
              let host = url.host, !host.isEmpty, url.user == nil, url.password == nil,
              url.query == nil, url.fragment == nil, ["", "/"].contains(url.path),
              let origin = url.url,
              let token = items.first(where: { $0.name == "token" })?.value,
              (22...256).contains(token.utf8.count),
              token.utf8.allSatisfy({ (65...90).contains($0) || (97...122).contains($0) || (48...57).contains($0) || $0 == 45 || $0 == 95 })
        else { throw ChatError("Open a pairing link from Trusty on your Mac.") }
        self.origin = origin
        self.token = token
    }
}

/// TEST_KEYS: only the debug build of Trusty Voice for the Mac, whose tests have no Touch ID (#14807).
enum PhoneSigningKey: Sendable {
    case enclave(SecureEnclave.P256.Signing.PrivateKey)
    #if targetEnvironment(simulator) || TEST_KEYS
    case simulator(P256.Signing.PrivateKey)
    #endif

    func signature(for data: Data) throws -> P256.Signing.ECDSASignature {
        switch self {
        case .enclave(let key): return try key.signature(for: data)
        #if targetEnvironment(simulator) || TEST_KEYS
        case .simulator(let key): return try key.signature(for: data)
        #endif
        }
    }
}

struct PairedMac: Codable {
    let origin: URL
    let keyBlob: Data
    let publicKey: String
    var identity: String?
    var pendingToken: String?

    init(invitation: PairingInvitation, context: LAContext) throws {
        origin = invitation.origin
        pendingToken = invitation.token
        #if targetEnvironment(simulator) || TEST_KEYS
        let key = P256.Signing.PrivateKey()
        keyBlob = key.rawRepresentation
        #else
        guard let access = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                    [.privateKeyUsage, .biometryCurrentSet], nil) else { throw ChatError("Biometric key protection is unavailable.") }
        let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access, authenticationContext: context)
        keyBlob = key.dataRepresentation
        #endif
        publicKey = key.publicKey.x963Representation.base64EncodedString()
    }

    var fingerprint: String {
        guard let bytes = Data(base64Encoded: publicKey) else { return "" }
        let digest = Array(SHA256.hash(data: bytes).prefix(8))
        return stride(from: 0, to: digest.count, by: 2).map {
            String(format: "%02X%02X", digest[$0], digest[$0 + 1])
        }.joined(separator: " ")
    }

    func unlock(context: LAContext) throws -> PhoneSigningKey {
        #if targetEnvironment(simulator) || TEST_KEYS
        return .simulator(try P256.Signing.PrivateKey(rawRepresentation: keyBlob))
        #else
        return .enclave(try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: keyBlob, authenticationContext: context))
        #endif
    }

    #if TEST_KEYS
    private static let itemName = "mobile-pairing.tests"
    #else
    private static let itemName = "mobile-pairing"
    #endif

    /// What each Keychain call below names. Not private, for the test of the name under TEST_KEYS.
    static var item: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: LocalIdentifiers.service(itemName),
         kSecAttrAccount as String: "paired-mac"]
    }

    static func load() throws -> Self? {
        var result: CFTypeRef?
        let status = SecItemCopyMatching(item.merging([kSecReturnData as String: true]) { $1 } as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw ChatError("Unlock your device to read its pairing.") }
        return try JSONDecoder().decode(Self.self, from: data)
    }

    func save() throws {
        let values = [kSecValueData as String: try JSONEncoder().encode(self)]
        var status = SecItemUpdate(Self.item as CFDictionary, values as CFDictionary)
        if status == errSecItemNotFound {
            var fields = Self.item.merging(values) { $1 }
            fields[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
            status = SecItemAdd(fields as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw ChatError("Couldn’t save this Mac’s pairing.") }
    }

    static func forget() throws {
        let result = SecItemDelete(item as CFDictionary)
        guard result == errSecSuccess || result == errSecItemNotFound else { throw ChatError("Couldn’t remove this pairing.") }
    }
}
