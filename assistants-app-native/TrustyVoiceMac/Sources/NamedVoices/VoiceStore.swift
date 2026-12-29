import CryptoKit
import Foundation

/// One remembered person. No sound is kept.
public struct StoredVoice: Codable, Equatable, Sendable {
    public var name: String
    /// Nil after the speaker model changed: old numbers are never compared, so they are deleted.
    public var numbers: [Float]?
    /// Which models and which way made the numbers.
    public var mark: String
    /// When the user confirmed that the person agreed.
    public var dates: [Date]

    public init(name: String, numbers: [Float]?, mark: String, dates: [Date]) {
        self.name = name
        self.numbers = numbers
        self.mark = mark
        self.dates = dates
    }
}

public enum VoiceStoreError: Error { case damaged }

/// Why: a voice tells who a person is, so it lies sealed on this Mac only and goes away completely on delete.
/// What: one file with all people, sealed with AES-GCM. Its first 36 bytes name the key. Each write has a new key, and
/// the old one is destroyed, so a copy of an old file cannot be opened. Without people there is no file and no key.
/// Only the user can read the folder, and it is excluded from the backup. No weaker key is ever used instead.
/// Test: `VoiceStoreTests`
public struct VoiceStore: Sendable {
    private static let idBytes = 36
    public let directory: URL
    let keys: any VoiceKeys
    var file: URL { directory.appending(path: "voices.sealed") }

    public init(directory: URL, keys: any VoiceKeys) {
        self.directory = directory
        self.keys = keys
    }

    public static let live = VoiceStore(directory: .applicationSupportDirectory.appending(path: "io.trusty.voice.mac/Voices",
                                                                                    directoryHint: .isDirectory),
                                        keys: EnclaveKeys())

    /// Without opening anything, so it never asks for a key.
    public var hasVoices: Bool { FileManager.default.fileExists(atPath: file.path(percentEncoded: false)) }

    /// Empty without a file. Throws when the file or its key cannot be read; nothing is changed then.
    public func read() throws -> [StoredVoice] {
        guard hasVoices else { return [] }
        let data = try Data(contentsOf: file)
        guard data.count > Self.idBytes, let id = String(data: data.prefix(Self.idBytes), encoding: .utf8) else {
            throw VoiceStoreError.damaged
        }
        let box = try AES.GCM.SealedBox(combined: data.dropFirst(Self.idBytes))
        return try JSONDecoder().decode([StoredVoice].self, from: AES.GCM.open(box, using: keys.key(id)))
    }

    /// Replaces all people. An empty list removes the file and every key.
    public func write(_ voices: [StoredVoice]) throws {
        guard !voices.isEmpty else { return try deleteAll() }
        let old = oldID
        let new = try keys.makeKey()
        do {
            guard let box = try AES.GCM.seal(JSONEncoder().encode(voices), using: new.key).combined else {
                throw VoiceStoreError.damaged
            }
            try prepare()
            let next = directory.appending(path: "voices.next")
            try (Data(new.id.utf8) + box).write(to: next)
            try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: next.path(percentEncoded: false))
            guard rename(next.path(percentEncoded: false), file.path(percentEncoded: false)) == 0 else {
                try? FileManager.default.removeItem(at: next)
                throw CocoaError(.fileWriteUnknown)
            }
        } catch {
            try? keys.destroy(new.id)
            throw error
        }
        // The old file is gone already; a key that stays opens nothing here.
        if let old { try? keys.destroy(old) }
    }

    /// Needs no readable file, so it also works when the key is lost.
    public func deleteAll() throws {
        if hasVoices { try FileManager.default.removeItem(at: file) }
        try keys.destroyAll()
    }

    private var oldID: String? {
        guard let data = try? Data(contentsOf: file), data.count > Self.idBytes else { return nil }
        return String(data: data.prefix(Self.idBytes), encoding: .utf8)
    }

    private func prepare() throws {
        let onlyUser: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true, attributes: onlyUser)
        try FileManager.default.setAttributes(onlyUser, ofItemAtPath: directory.path(percentEncoded: false))
        var url = directory, values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
    }
}
