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

    private let folder: URL
    private let draftFolder: URL
    private let account: String
    private var key: SymmetricKey?
    private var versions: [String: UInt64] = [:]
    // #13218: read() and save() swallow errors; this makes them visible.
    private static let log = Logger(subsystem: LocalIdentifiers.service("conversation-cache"), category: "ConversationCache")

    init(identity: String, root: URL = .cachesDirectory, key: SymmetricKey? = nil, draftRoot: URL = .applicationSupportDirectory) {
        account = Self.digest("TA-local:47617/" + identity)
        folder = root.appending(path: "TrustyConversationCache/v1/" + account)
        draftFolder = draftRoot.appending(path: "Trusty Workspace Drafts/v1").appending(path: account)
        self.key = key
    }

    private static func digest(_ string: String) -> String {
        SHA256.hash(data: Data(string.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    private func encryptionKey() throws -> SymmetricKey {
        if let key { return key }
        let item: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                  kSecAttrService as String: LocalIdentifiers.service("conversation-cache"),
                                  kSecAttrAccount as String: account]
        var result: CFTypeRef?
        let status = SecItemCopyMatching(item.merging([kSecReturnData as String: true]) { $1 } as CFDictionary, &result)
        let material: SymmetricKey
        if status == errSecSuccess, let data = result as? Data {
            material = SymmetricKey(data: data)
        } else if status == errSecItemNotFound {
            material = SymmetricKey(size: .bits256)
            let attributes = item.merging([kSecValueData as String: material.withUnsafeBytes { Data($0) },
                                           kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly]) { $1 }
            guard SecItemAdd(attributes as CFDictionary, nil) == errSecSuccess else { throw CocoaError(.fileWriteNoPermission) }
        } else { throw CocoaError(.fileReadNoPermission) }
        key = material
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

    private func file(_ thread: ThreadKey?) -> String {
        guard let thread else { return "index" }
        return Self.digest(thread.assistant + "\u{0}" + thread.thread)
    }

    func read<T: Decodable & Sendable>(_ type: T.Type, thread: ThreadKey? = nil) -> T? {
        do {
            let data = try Data(contentsOf: folder.appending(path: file(thread)))
            let plain = try AES.GCM.open(AES.GCM.SealedBox(combined: data), using: encryptionKey())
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
            let sealed = try AES.GCM.seal(data, using: encryptionKey())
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
