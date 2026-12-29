import CryptoKit
import Foundation
import Testing
@testable import NamedVoices

/// Keys in memory, in place of the Secure Enclave and the Keychain.
final class MemoryKeys: VoiceKeys, @unchecked Sendable {
    struct Refused: Error {}
    var keys: [String: SymmetricKey] = [:]
    var refuses = false
    /// As after a crash between the new file and the end of the old key.
    var keepsAll = false
    private(set) var made = 0

    func key(_ id: String) throws -> SymmetricKey {
        guard !refuses, let key = keys[id] else { throw Refused() }
        return key
    }
    func makeKey() throws -> (id: String, key: SymmetricKey) {
        guard !refuses else { throw Refused() }
        made += 1
        let id = UUID().uuidString, key = SymmetricKey(size: .bits256)
        keys[id] = key
        return (id, key)
    }
    func destroy(_ id: String) throws {
        guard !keepsAll else { throw Refused() }
        keys[id] = nil
    }
    func ids() throws -> [String] { Array(keys.keys) }
    func destroyAll() throws { keys = [:] }
}

private func folder() -> URL { URL.temporaryDirectory.appending(path: "voices-\(UUID().uuidString)", directoryHint: .isDirectory) }
private let anna = StoredVoice(name: "Anna", numbers: [1, 0], mark: "m1", dates: [Date(timeIntervalSince1970: 1_000)])
private let ben = StoredVoice(name: "Ben", numbers: [0, 1], mark: "m1", dates: [Date(timeIntervalSince1970: 2_000)])

struct VoiceStoreTests {
    @Test func nothingExistsUntilTheFirstWrite() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        #expect(!store.hasVoices)
        #expect(try store.read().isEmpty)
        #expect(keys.made == 0 && !FileManager.default.fileExists(atPath: store.directory.path(percentEncoded: false)))
    }

    @Test func theFileIsSealedOwnerOnlyAndNotInTheBackup() throws {
        let store = VoiceStore(directory: folder(), keys: MemoryKeys())
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna])
        let bytes = try Data(contentsOf: store.file)
        #expect(bytes.range(of: Data("Anna".utf8)) == nil)
        #expect(try store.read() == [anna])
        let path = store.file.path(percentEncoded: false)
        #expect(try FileManager.default.attributesOfItem(atPath: path)[.posixPermissions] as? Int == 0o600)
        #expect(try store.directory.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
    }

    @Test func eachWriteHasANewKeyAndTheOldOneIsDestroyed() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna, ben])
        let first = Array(keys.keys.keys)
        try store.write([ben])
        #expect(keys.keys.count == 1 && Array(keys.keys.keys) != first)
        #expect(try store.read() == [ben])
    }

    @Test func theLastDeleteRemovesFileAndKey() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna])
        try store.write([])
        #expect(!store.hasVoices && keys.keys.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: store.directory.path(percentEncoded: false)))
    }

    @Test func aRefusedKeyStoresNothing() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        keys.refuses = true
        #expect(throws: (any Error).self) { try store.write([anna]) }
        #expect(!store.hasVoices)
    }

    @Test func aDamagedFileIsAnErrorAndStaysAsItIs() throws {
        let store = VoiceStore(directory: folder(), keys: MemoryKeys())
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna])
        try Data("damaged".utf8).write(to: store.file)
        #expect(throws: (any Error).self) { try store.read() }
        #expect(try Data(contentsOf: store.file) == Data("damaged".utf8))
    }

    @Test func aKeyThatWasNotDestroyedGoesWithTheNextWrite() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna, ben])
        keys.keepsAll = true
        try store.write([ben])
        #expect(keys.keys.count == 2)
        #expect(try store.read() == [ben])
        keys.keepsAll = false
        try store.write([ben])
        #expect(keys.keys.count == 1)
    }

    @Test func theStartRemovesWhatACrashLeft() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna])
        let own = Array(keys.keys.keys), next = store.directory.appending(path: "voices.next")
        keys.keys["left"] = SymmetricKey(size: .bits256)
        try Data("half".utf8).write(to: next)
        store.tidy()
        #expect(Array(keys.keys.keys) == own)
        #expect(!FileManager.default.fileExists(atPath: next.path(percentEncoded: false)))
        #expect(try store.read() == [anna])
    }

    @Test func theStartDestroysEveryKeyWhenTheFileIsGone() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna])
        try FileManager.default.removeItem(at: store.file)
        store.tidy()
        #expect(keys.keys.isEmpty)
    }

    @Test func aDamagedFileDestroysNoKey() throws {
        let keys = MemoryKeys(), store = VoiceStore(directory: folder(), keys: keys)
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna])
        keys.keys["other"] = SymmetricKey(size: .bits256)
        try Data("damaged".utf8).write(to: store.file)
        store.tidy()
        #expect(keys.keys.count == 2)
    }

    @Test func deleteAllRemovesAHalfWrittenFile() throws {
        let store = VoiceStore(directory: folder(), keys: MemoryKeys())
        defer { try? FileManager.default.removeItem(at: store.directory) }
        try store.write([anna])
        let next = store.directory.appending(path: "voices.next")
        try Data("half".utf8).write(to: next)
        try store.deleteAll()
        #expect(!FileManager.default.fileExists(atPath: next.path(percentEncoded: false)))
    }
}
