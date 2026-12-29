import CryptoKit
import Darwin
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

/// Why: a voice tells who a person is, so it lies sealed on this Mac only, and a delete takes its key away.
/// What: one file with all people, sealed with AES-GCM. Its first 36 bytes name the key. Each write has a new key, and
/// then every other key is destroyed; `tidy` does what a crash left undone. A disk snapshot can still hold an old file
/// together with its key item. Without people there is no file and no key.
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
        // Before the key, so that a key never exists without the folder that `tidy` looks for.
        try prepare()
        let new = try keys.makeKey()
        do {
            guard let box = try AES.GCM.seal(JSONEncoder().encode(voices), using: new.key).combined else {
                throw VoiceStoreError.damaged
            }
            try (Data(new.id.utf8) + box).write(to: next)
            try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: next.path(percentEncoded: false))
            // On the disk before it takes the old file's place: a power cut leaves the old file or the new one.
            guard Self.flush(next) else { throw CocoaError(.fileWriteUnknown) }
            guard rename(next.path(percentEncoded: false), file.path(percentEncoded: false)) == 0 else {
                throw CocoaError(.fileWriteUnknown)
            }
        } catch {
            try? FileManager.default.removeItem(at: next)
            try? keys.destroy(new.id)
            throw error
        }
        // The old keys go only when the new name is on the disk too. What stays goes with the next write or `tidy`.
        if Self.flush(directory) { destroyKeys(except: new.id) }
    }

    /// Needs no readable file, so it also works when the key is lost.
    public func deleteAll() throws {
        try removeNext()
        if hasVoices { try FileManager.default.removeItem(at: file) }
        try keys.destroyAll()
        // Without the folder a later start asks the Keychain nothing.
        rmdir(directory.path(percentEncoded: false))
    }

    /// At the start: removes what a crash left. It opens no key. Without a folder nothing was ever stored.
    public func tidy() {
        guard FileManager.default.fileExists(atPath: directory.path(percentEncoded: false)) else { return }
        try? removeNext()
        guard hasVoices else {
            if (try? keys.destroyAll()) != nil { rmdir(directory.path(percentEncoded: false)) }
            return
        }
        // Only when the key of the file is there for sure: a damaged file destroys nothing.
        if let id = fileID, (try? keys.ids())?.contains(id) == true { destroyKeys(except: id) }
    }

    /// To the disk itself, not only into the drive's cache.
    private static func flush(_ url: URL) -> Bool {
        let descriptor = open(url.path(percentEncoded: false), O_RDONLY)
        guard descriptor >= 0 else { return false }
        defer { close(descriptor) }
        return fcntl(descriptor, F_FULLFSYNC) == 0 || fsync(descriptor) == 0
    }

    private var next: URL { directory.appending(path: "voices.next") }

    private func removeNext() throws {
        if FileManager.default.fileExists(atPath: next.path(percentEncoded: false)) {
            try FileManager.default.removeItem(at: next)
        }
    }

    private func destroyKeys(except kept: String) {
        for id in (try? keys.ids()) ?? [] where id != kept { try? keys.destroy(id) }
    }

    private var fileID: String? {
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
