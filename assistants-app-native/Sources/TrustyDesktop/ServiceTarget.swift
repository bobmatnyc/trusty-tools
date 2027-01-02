import Foundation
import LocalAuthentication
import Security
import SwiftUI

/// Why: a build on the development Mac reaches the local service or the production host, and the owner must
/// always see which one (#14728). The production host belongs to one installation, so no source file names it.
/// What: the two services. The choice is kept in UserDefaults under `defaultsKey`; an absent or unknown value
/// reads as Dev. `prodOrigin(info:)` reads the production host from the `TAProdHost` Info.plist key, which
/// NativeSession/build-app.sh fills from `TA_PROD_HOST` in the untracked Config/Local.xcconfig.
/// Test: `testTheChoiceOutlivesARestart`, `testAnUnknownStoredChoiceIsDev`, `testOnlyTheProdOriginIsProd`,
/// `testTheProdOriginComesOnlyFromLocalConfig`.
enum ServiceTarget: String, CaseIterable, Identifiable, Sendable {
    case dev, prod

    static let defaultsKey = "service.target"
    static let prodHostKey = "TAProdHost"
    static let prodNotConfigured = "Prod is not configured in this build. Set TA_PROD_HOST in Config/Local.xcconfig and rebuild the app."

    /// The production gateway, https on port 443, or nil when this build has no valid `TAProdHost`.
    /// An empty, unexpanded or malformed value is not configured; nothing falls back to another host.
    static func prodOrigin(info: [String: Any]? = Bundle.main.infoDictionary) -> URL? {
        guard let host = (info?[prodHostKey] as? String)?.lowercased(), isHostName(host),
              let url = URL(string: "https://" + host), url.host == host else { return nil }
        return url
    }

    /// Dot-separated labels of letters, digits and inner hyphens only: no scheme, port, path or user.
    private static func isHostName(_ text: String) -> Bool {
        let labels = text.split(separator: ".", omittingEmptySubsequences: false)
        return text.count <= 253 && labels.count >= 2 && labels.allSatisfy { label in
            (1...63).contains(label.count) && label.first != "-" && label.last != "-"
                && label.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }
        }
    }

    var id: String { rawValue }
    var title: String {
        switch self {
        case .dev: "Dev"
        case .prod: "Prod"
        }
    }
    var detail: String {
        switch self {
        case .dev: "The local service on this Mac"
        case .prod: "The production host, over the private network"
        }
    }

    static func stored(in defaults: UserDefaults = .standard) -> ServiceTarget {
        defaults.string(forKey: defaultsKey).flatMap(Self.init(rawValue:)) ?? .dev
    }

    func store(in defaults: UserDefaults = .standard) { defaults.set(rawValue, forKey: Self.defaultsKey) }

    /// True only for https with the host and port of `origin` and no user or password.
    static func isProd(_ url: URL, origin: URL) -> Bool {
        url.scheme == "https" && url.host == origin.host && (url.port ?? 443) == (origin.port ?? 443)
            && url.user == nil && url.password == nil
    }
}

/// One generic-password Keychain item, readable on this device only, once it is unlocked.
struct KeychainSlot: Sendable, Equatable {
    let service: String
    let account: String

    private var item: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
         kSecAttrAccount as String: account]
    }

    func read() throws -> Data? {
        var result: CFTypeRef?
        let status = LoginKeychain.read(item.merging([kSecReturnData as String: true]) { $1 } as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw ChatError("Unlock this Mac to read its pairing.") }
        return data
    }

    func write(_ data: Data) throws {
        let values = [kSecValueData as String: data]
        var status = LoginKeychain.update(item as CFDictionary, values as CFDictionary)
        if status == errSecItemNotFound {
            var fields = item.merging(values) { $1 }
            fields[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
            status = LoginKeychain.add(fields as CFDictionary)
        }
        guard status == errSecSuccess else { throw ChatError("Couldn’t save this Mac’s pairing.") }
    }

    func delete() throws {
        let status = LoginKeychain.delete(item as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw ChatError("Couldn’t remove this pairing.") }
    }
}

/// Why: Dev and Prod must share no cache, draft, sign-in record or Keychain item (#14728).
/// What: every place where one service keeps data on this Mac. Dev keeps the names of the builds before #14728,
/// so its saved conversations and drafts stay. Prod keeps its files in "Trusty Prod" folders of its own and its
/// Keychain items under `prod.` service names. The gate builds its caches and its sign-in record only from here.
/// Test: `testDevAndProdShareNoStorePathOrKeychainItem`, `testDevKeepsTheNamesOfEarlierBuilds`.
struct ServiceStorage: Sendable {
    let target: ServiceTarget
    let cacheRoot: URL
    let draftRoot: URL
    /// The Keychain service of the conversation and draft keys.
    let cacheService: String
    /// Prod only: the Keychain item of this Mac's pairing with the production host.
    let pairing: KeychainSlot?
    /// Dev only: the sealed key that unlocks the local session.
    let devUnlockKey: URL?
    /// Deletes this service's saved conversations and their keys. Only a test gives another one.
    private let discardSaved: SignInRecord.Discard

    init(_ target: ServiceTarget, caches: URL = .cachesDirectory, support: URL = .applicationSupportDirectory,
         info: [String: Any]? = Bundle.main.infoDictionary,
         discardSaved: @escaping SignInRecord.Discard = SignInRecord.deleteSaved) {
        self.target = target
        self.discardSaved = discardSaved
        switch target {
        case .dev:
            cacheRoot = caches
            draftRoot = support
            cacheService = LocalIdentifiers.service("conversation-cache", info: info)
            pairing = nil
            devUnlockKey = support.appending(path: "Trusty Native Session/mac-unlock.sealed")
        case .prod:
            cacheRoot = caches.appending(path: "Trusty Prod", directoryHint: .isDirectory)
            draftRoot = support.appending(path: "Trusty Prod", directoryHint: .isDirectory)
            cacheService = LocalIdentifiers.service("prod.conversation-cache", info: info)
            pairing = KeychainSlot(service: LocalIdentifiers.service("prod.device-pairing", info: info), account: "paired-prod")
            devUnlockKey = nil
        }
    }

    func cache(identity: String) -> ConversationCache {
        ConversationCache(identity: identity, root: cacheRoot, draftRoot: draftRoot, service: cacheService)
    }

    func record(clock: SignInClock) -> SignInRecord {
        SignInRecord(clock: clock, root: cacheRoot, service: cacheService, discardSaved: discardSaved)
    }

    var unsentFile: URL { ConversationCache.unsentFile(in: draftRoot) }
}

/// Always in the window's toolbar, locked or not: which service this window talks to, and the switch.
struct ServicePicker: View {
    let gate: SessionGate

    var body: some View {
        Picker("Service", selection: Binding(get: { gate.target }, set: { gate.choose($0) })) {
            ForEach(ServiceTarget.allCases) { Text($0.title).tag($0) }
        }
        .pickerStyle(.segmented).fixedSize()
        .disabled(gate.switchBlocker != nil)
        .help(gate.switchBlocker ?? "\(gate.target.title): \(gate.target.detail)")
        .accessibilityLabel("Service: \(gate.target.title)")
    }
}

/// Why: the gate must be testable without Touch ID, the local verifier or the Keychain, and Dev and Prod must
/// open through separate paths only (#14728).
/// What: how the gate authenticates the owner, opens Dev, and builds the Prod sign-in for a storage and
/// `prodOrigin`.
/// Prod's Touch ID policy is biometric only, because its device key is bound to the current Touch ID set.
/// Test: `testA502ShowsTheErrorAndNeverReachesDev`.
@MainActor struct ServiceConnect {
    var storage: @MainActor (ServiceTarget) -> ServiceStorage = { ServiceStorage($0) }
    var authorize: @MainActor (LAContext, ServiceTarget) async throws -> Void = { try await ServiceConnect.evaluate($0, $1) }
    /// Dev: the session and the enrolled public key that owns its cache.
    var openDev: @MainActor (LAContext, SignInAuthority, ServiceStorage) throws -> (NativeSession, String?) = { context, authority, storage in
        let session = try NativeSession.open(context: context, authority: authority, unlockKey: storage.devUnlockKey)
        let enrollment = Bundle.main.url(forResource: "enrollment", withExtension: "json")
            .flatMap { try? Data(contentsOf: $0) }
            .flatMap { try? JSONDecoder().decode([String: String].self, from: $0) }
        return (session, enrollment?["publicKey"])
    }
    /// The production gateway of this build; nil when the build has no Prod host (#14728).
    var prodOrigin: URL? = ServiceTarget.prodOrigin()
    var prod: @MainActor (ServiceStorage, URL) -> ProdSignIn = { storage, origin in
        ProdSignIn(origin: origin, store: storage.pairing.map(PairingStore.keychain) ?? .unavailable,
                   unsentFile: storage.unsentFile)
    }

    static var live: ServiceConnect { ServiceConnect() }

    static func evaluate(_ context: LAContext, _ target: ServiceTarget) async throws {
        let policy: LAPolicy = target == .prod ? .deviceOwnerAuthenticationWithBiometrics : .deviceOwnerAuthentication
        var failure: NSError?
        guard context.canEvaluatePolicy(policy, error: &failure) else {
            throw ChatError(failure?.localizedDescription ?? "macOS could not authenticate this account.")
        }
        let reason = target == .prod ? "Unlock Trusty Assistants and sign this Mac’s requests to Prod."
            : "Unlock Trusty Assistants and sign this session’s requests."
        guard try await context.evaluatePolicy(policy, localizedReason: reason) else {
            throw ChatError("Authentication did not unlock this session.")
        }
    }
}
