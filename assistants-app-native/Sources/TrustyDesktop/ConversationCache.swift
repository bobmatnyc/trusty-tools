import Foundation
import CryptoKit
import Security
import os

/// Only attached to a store after successful authorization by the enrolled identity.
actor ConversationCache {
    struct Index: Codable {
        let threads: [ThreadItem]
        let assistants: [String]
        let defaultAgent: String?
        let selection: ThreadKey?
        var projects: [WorkspaceProject]? = nil
    }

    nonisolated let folder: URL
    nonisolated let draftFolder: URL
    private let account: String
    nonisolated let unsentFile: URL
    /// The Keychain service of this cache's keys; Dev and Prod use different ones (#14728).
    nonisolated let keychainService: String
    /// One key for every file, from a test.
    private let givenKey: SymmetricKey?
    private var keys: [String: SymmetricKey] = [:]
    private var versions: [String: UInt64] = [:]
    // #13218: read() and save() swallow errors; this makes them visible.
    private static let log = Logger(subsystem: LocalIdentifiers.service("conversation-cache"), category: "ConversationCache")

    typealias KeychainRead = @Sendable (CFDictionary, UnsafeMutablePointer<CFTypeRef?>?) -> OSStatus
    private let readKeychain: KeychainRead
    typealias KeychainDelete = @Sendable (CFDictionary) -> OSStatus

    init(identity: String, root: URL = .cachesDirectory, key: SymmetricKey? = nil, draftRoot: URL = .applicationSupportDirectory,
         service: String = ConversationCache.defaultService,
         readKeychain: @escaping KeychainRead = { LoginKeychain.read($0, $1) }) {
        self.readKeychain = readKeychain
        keychainService = service
        account = Self.account(identity)
        folder = Self.folder(account, in: root)
        draftFolder = draftRoot.appending(path: "Trusty Workspace Drafts/v1").appending(path: account)
        unsentFile = Self.unsentFile(in: draftRoot)
        givenKey = key
    }

    private static func account(_ identity: String) -> String { digest("TA-local:47617/" + identity) }
    private static func folder(_ account: String, in root: URL) -> URL { root.appending(path: "TrustyConversationCache/v1/" + account) }

    /// The Keychain service of the builds before #14728; Dev keeps it.
    static var defaultService: String { LocalIdentifiers.service("conversation-cache") }

    private static func keyItem(_ name: String, service: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: service,
         kSecAttrAccount as String: name]
    }

    /// The conversations have a key of their own, so the sign-in cap can end them and leave the owner's drafts (#13125).
    private static func transcripts(_ account: String) -> String { account + "/transcripts" }

    /// Why: at the sign-in cap the saved conversations must become unreadable, not only hidden (#13125 B-3).
    /// What: deletes the files of every identity under `root` and each one's transcript key, so a cache made later
    /// cannot open them. Each step runs also when the other fails. Files of the build before #13125, which open with
    /// the drafts key, are in the same folders. Drafts and the unsent message (#14459) are the owner's own words and stay.
    /// Only a test gives `deleteKey`.
    /// Test: `testCapDeletesTranscriptKeyAndKeepsTheOwnersWords`, `testConversationsOfTheOlderBuildAreDeletedOnce`,
    /// `testEveryIdentityLosesItsKeyAndFilesAlsoWhenTheKeychainRefuses`.
    static func discardTranscripts(root: URL = .cachesDirectory, service: String = ConversationCache.defaultService,
                                   deleteKey: KeychainDelete = { LoginKeychain.delete($0) }) {
        // No folder means that nothing is saved.
        let names = (try? FileManager.default.contentsOfDirectory(atPath: folder("", in: root).path)) ?? []
        for name in names {
            let status = deleteKey(keyItem(transcripts(name), service: service) as CFDictionary)
            if status != errSecSuccess, status != errSecItemNotFound {
                log.error("transcript key not deleted: \(status, privacy: .public)")
            }
            do { try FileManager.default.removeItem(at: folder(name, in: root)) }
            catch let error as CocoaError where error.code == .fileNoSuchFile {}
            catch {
                let e = error as NSError
                log.error("transcripts not deleted: \(e.domain, privacy: .public) \(e.code, privacy: .public)")
            }
        }
    }

    private static func digest(_ string: String) -> String {
        SHA256.hash(data: Data(string.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    /// The key of the drafts and the unsent message.
    private func encryptionKey() throws -> SymmetricKey { try encryptionKey(account) }
    private func transcriptKey() throws -> SymmetricKey { try encryptionKey(Self.transcripts(account)) }

    private func encryptionKey(_ name: String) throws -> SymmetricKey {
        if let key = givenKey ?? keys[name] { return key }
        let item = Self.keyItem(name, service: keychainService)
        var result: CFTypeRef?
        let status = readKeychain(item.merging([kSecReturnData as String: true]) { $1 } as CFDictionary, &result)
        let material: SymmetricKey
        if status == errSecSuccess, let data = result as? Data {
            material = SymmetricKey(data: data)
        } else if status == errSecItemNotFound {
            material = SymmetricKey(size: .bits256)
            let attributes = item.merging([kSecValueData as String: material.withUnsafeBytes { Data($0) },
                                           kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly]) { $1 }
            guard LoginKeychain.add(attributes as CFDictionary) == errSecSuccess else { throw CocoaError(.fileWriteNoPermission) }
        } else { throw CocoaError(.fileReadNoPermission) }
        keys[name] = material
        return material
    }

    // Drafts are user-authored and outlive cache eviction. The signed identity's
    // device-only key seals every file; the scope includes its conversation.
    private func workspaceDraftURL(_ scope: String) -> URL {
        draftFolder.appending(path: Self.digest(scope))
    }

    func readWorkspaceDraft(_ scope: String) throws -> Data? {
        let url = workspaceDraftURL(scope)
        do {
            let bytes = try Data(contentsOf: url)
            return try AES.GCM.open(AES.GCM.SealedBox(combined: bytes), using: encryptionKey())
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile { return nil }
    }

    func writeWorkspaceDraft(_ data: Data?, scope: String, revision: UInt64) throws {
        let url = workspaceDraftURL(scope)
        let key = "draft/" + url.lastPathComponent
        guard revision >= versions[key, default: 0] else { return }
        if let data {
            let sealed = try AES.GCM.seal(data, using: encryptionKey())
            guard let bytes = sealed.combined else { throw CocoaError(.fileWriteUnknown) }
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true,
                                                     attributes: [.posixPermissions: 0o700])
            #if os(iOS)
            try bytes.write(to: url, options: [.atomic, .completeFileProtection])
            #else
            try bytes.write(to: url, options: .atomic)
            #endif
        } else {
            do { try FileManager.default.removeItem(at: url) }
            catch let error as CocoaError where error.code == .fileNoSuchFile { }
        }
        versions[key] = revision
    }

    /// The one message that waits on the device while a shortcut runs (#14459).
    struct Unsent: Codable, Equatable { let key: ThreadKey; let text: String }

    /// The file was read and the key was there, but the content does not open. Any other error can pass.
    struct BadUnsent: Error {}

    /// One place for every account, so it can be emptied without knowing whose text it holds.
    static func unsentFile(in root: URL = .applicationSupportDirectory) -> URL { root.appending(path: "Trusty Unsent Message/v1") }

    static func removeUnsent(at place: URL = ConversationCache.unsentFile()) throws {
        do { try FileManager.default.removeItem(at: place) }
        catch let error as CocoaError where error.code == .fileNoSuchFile {}
    }

    func keepUnsent(_ unsent: Unsent) throws {
        // The account is part of the seal, so no other account opens it.
        let sealed = try AES.GCM.seal(JSONEncoder().encode(unsent), using: encryptionKey(), authenticating: Data(account.utf8))
        guard let bytes = sealed.combined else { throw CocoaError(.fileWriteUnknown) }
        // The folder leaves the backup before the file is there.
        var folder = unsentFile.deletingLastPathComponent(), values = URLResourceValues()
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        values.isExcludedFromBackup = true
        try folder.setResourceValues(values)
        #if os(iOS)
        try bytes.write(to: unsentFile, options: [.atomic, .completeFileProtection])
        #else
        try bytes.write(to: unsentFile, options: .atomic)
        #endif
    }

    /// nil when there is none. Throws `BadUnsent` only when no later try can help.
    func readUnsent() throws -> Unsent? {
        let bytes: Data
        do { bytes = try Data(contentsOf: unsentFile) }
        catch let error as CocoaError where error.code == .fileReadNoSuchFile { return nil }
        let secret = try encryptionKey()
        do {
            let plain = try AES.GCM.open(AES.GCM.SealedBox(combined: bytes), using: secret, authenticating: Data(account.utf8))
            return try JSONDecoder().decode(Unsent.self, from: plain)
        } catch { throw BadUnsent() }
    }

    private func file(_ thread: ThreadKey?) -> String {
        guard let thread else { return "index" }
        return Self.digest(thread.assistant + "\u{0}" + thread.thread)
    }

    func read<T: Decodable & Sendable>(_ type: T.Type, thread: ThreadKey? = nil) -> T? {
        do {
            let data = try Data(contentsOf: folder.appending(path: file(thread)))
            let plain = try AES.GCM.open(AES.GCM.SealedBox(combined: data), using: transcriptKey())
            return try JSONDecoder().decode(type, from: plain)
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return nil
        } catch {
            // #13218: a keychain or decrypt failure read as "no rows"; log it, the cache stays best-effort.
            let e = error as NSError
            Self.log.error("conversation cache read failed: \(e.domain, privacy: .public) \(e.code, privacy: .public)")
            return nil
        }
    }

    func save<T: Encodable & Sendable>(_ value: T, thread: ThreadKey? = nil, version: UInt64) {
        let name = file(thread)
        guard version >= versions[name, default: 0] else { return }
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            let data = try JSONEncoder().encode(value)
            let sealed = try AES.GCM.seal(data, using: transcriptKey())
            try sealed.combined?.write(to: folder.appending(path: name), options: .atomic)
            versions[name] = version
        } catch {
            // A cache write is optional. The service owns the transcript.
            // #13218: log the failure so a missing keychain entitlement is visible.
            let e = error as NSError
            Self.log.error("conversation cache write failed: \(e.domain, privacy: .public) \(e.code, privacy: .public)")
        }
    }
}

/// Why: a Mac unit test that forgets its stand-in must not touch a saved key of whoever runs it (#13499).
/// What: the only place of the Mac app that calls the system's Keychain. Each function passes its arguments on and
/// returns the system's status. In a debug build for the Mac, a unit test is stopped before the call; a release build
/// has no such check, and the iPhone's tests use the Keychain of the simulator.
/// Test: `testAUnitTestIsStoppedBeforeTheKeychainForDevAndProdNames`, `testOnlyLoginKeychainCallsTheSystem`.
enum LoginKeychain {
    static func read(_ query: CFDictionary, _ result: UnsafeMutablePointer<CFTypeRef?>?) -> OSStatus {
        guarded(query, call: { SecItemCopyMatching(query, result) })
    }
    static func add(_ item: CFDictionary) -> OSStatus { guarded(item, call: { SecItemAdd(item, nil) }) }
    static func update(_ item: CFDictionary, _ values: CFDictionary) -> OSStatus {
        guarded(item, call: { SecItemUpdate(item, values) })
    }
    static func delete(_ item: CFDictionary) -> OSStatus { guarded(item, call: { SecItemDelete(item) }) }

    #if DEBUG && os(macOS)
    static let inTest = NSClassFromString("XCTestCase") != nil

    /// Only the guard's own test gives `stop`.
    static func guarded(_ item: CFDictionary, call: () -> OSStatus, stop: (String) -> Void = { fatalError($0) }) -> OSStatus {
        guard inTest else { return call() }
        let service = (item as NSDictionary)[kSecAttrService as String] as? String ?? "no service"
        stop("A unit test asked the login Keychain for \(service). Give it FakeKeychain or OwnCaches.")
        return errSecNotAvailable
    }
    #else
    private static func guarded(_ item: CFDictionary, call: () -> OSStatus) -> OSStatus { call() }
    #endif
}
