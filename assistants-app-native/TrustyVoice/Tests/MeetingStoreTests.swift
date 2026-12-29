import AVFAudio
import Foundation
import Testing
@testable import TrustyVoice

/// A store in its own new directory.
func temporaryStore() -> MeetingStore {
    MeetingStore(root: .temporaryDirectory.appending(path: "meetings-\(UUID().uuidString)", directoryHint: .isDirectory))
}

struct MeetingStoreTests {
    private let store = temporaryStore()

    /// A directory as a killed app leaves it: the header counts no sound.
    private func crashed(at date: Date, sounds: [Int]) throws -> URL {
        let directory = try store.begin(at: date)
        for (index, bytes) in sounds.enumerated() {
            var data = WaveFile.header(dataBytes: 0)
            data.append(Data(repeating: 1, count: bytes))
            try data.write(to: directory.appending(path: "000\(index + 1).wav"))
        }
        return directory
    }

    private func allow(_ permissions: Int, _ url: URL) throws {
        try FileManager.default.setAttributes([.posixPermissions: permissions], ofItemAtPath: url.path(percentEncoded: false))
    }

    /// Only a directory that does not exist yet is an empty list.
    @Test func aListThatCannotBeReadIsAnError() throws {
        #expect(try store.list().isEmpty)
        try store.confirmNotice()
        try allow(0, store.root)
        #expect(throws: (any Error).self) { try store.list() }
        #expect(!store.isNoticeConfirmed, "in doubt it asks again")
        try allow(0o700, store.root)
        try FileManager.default.removeItem(at: store.root)
        try Data().write(to: store.root.deletingLastPathComponent().appending(path: store.root.lastPathComponent))
        #expect(throws: (any Error).self, "a file in its place") { try store.list() }
    }

    @Test func oneUnreadableRecordingDoesNotHideTheOthers() throws {
        let broken = try crashed(at: Date(timeIntervalSince1970: 1), sounds: [32_000])
        try store.finish(try crashed(at: Date(timeIntervalSince1970: 2), sounds: [32_000]))
        try allow(0, broken)
        #expect(try store.list().map(\.isUnreadable) == [false, true])
        #expect(try store.list().first?.seconds == 1)
        try allow(0o700, broken)
    }

    /// The first file may only be read, so a needless repair of it would fail.
    @Test func recoveryLeavesAFileWithATrueHeaderAlone() throws {
        let directory = try crashed(at: Date(timeIntervalSince1970: 1), sounds: [0, 32_000])
        let good = directory.appending(path: "0001.wav")
        try (WaveFile.header(dataBytes: 32_000) + Data(repeating: 1, count: 32_000)).write(to: good)
        try allow(0o400, good)
        let result = store.recover()
        #expect(result.closed == 1)
        #expect(result.error == nil)
        #expect(try store.list().first?.seconds == 2)
    }

    @Test func theNoticeStaysConfirmed() throws {
        #expect(!store.isNoticeConfirmed)
        try store.confirmNotice()
        #expect(store.isNoticeConfirmed)
        #expect(MeetingStore(root: store.root).isNoticeConfirmed)
        #expect(try store.list().isEmpty)
    }

    @Test func recordingsAreOutsideTheBackupAndTheFilesApp() throws {
        let directory = try store.begin()
        for url in [store.root, directory] {
            let fresh = URL(filePath: url.path(percentEncoded: false))
            #expect(try fresh.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
        }
        #expect(MeetingStore.protection == .completeUnlessOpen)
        #expect(MeetingStore().root.path().contains("/Library/Application%20Support/"))
        for key in ["UIFileSharingEnabled", "LSSupportsOpeningDocumentsInPlace"] {
            #expect(Bundle.main.object(forInfoDictionaryKey: key) == nil)
        }
    }

    @Test func anUnfinishedRecordingIsClosedAndPlayable() throws {
        _ = try crashed(at: Date(timeIntervalSince1970: 1), sounds: [32_000, 16_001])
        #expect(try store.list().map(\.isUnfinished) == [true])
        let result = store.recover()
        #expect(result.closed == 1)
        #expect(result.error == nil)
        let recording = try #require(try store.list().first)
        #expect(!recording.isUnfinished)
        #expect(recording.seconds == 1.5)
        #expect(try recording.chunks.map { try AVAudioFile(forReading: $0).length } == [16_000, 8_000])
        #expect(store.recover().closed == 0, "only once")
    }

    @Test func anUnfinishedRecordingWithoutSoundGoesAway() throws {
        _ = try crashed(at: Date(timeIntervalSince1970: 1), sounds: [0])
        _ = try crashed(at: Date(timeIntervalSince1970: 2), sounds: [])
        let result = store.recover()
        #expect(result.closed == 0)
        #expect(result.error == nil)
        #expect(try store.list().isEmpty)
    }

    @Test func oneRecordingThatCannotBeClosedDoesNotStopTheOthers() throws {
        let broken = try crashed(at: Date(timeIntervalSince1970: 2), sounds: [])
        let chunk = broken.appending(path: "0001.wav")
        try WaveFile.header(dataBytes: 0).write(to: chunk)
        try allow(0, chunk)
        _ = try crashed(at: Date(timeIntervalSince1970: 1), sounds: [32_000])
        let result = store.recover()
        #expect(result.closed == 1)
        #expect(result.error != nil)
        #expect(try store.list().map(\.isUnfinished) == [true, false], "it is still listed")
    }

    @Test func deleteRemovesAllFiles() throws {
        let directory = try crashed(at: Date(timeIntervalSince1970: 1), sounds: [32_000, 32_000])
        _ = try crashed(at: Date(timeIntervalSince1970: 2), sounds: [32_000])
        let old = try #require(try store.list().last)
        try store.delete(old)
        #expect(!FileManager.default.fileExists(atPath: directory.path(percentEncoded: false)))
        #expect(try store.list().count == 1)
    }

    @Test func aDeleteThatRemovesNothingIsAnError() throws {
        _ = try crashed(at: Date(timeIntervalSince1970: 1), sounds: [32_000])
        let recording = try #require(try store.list().first)
        var refusing = store
        refusing.remove = { _ in throw Refusal() }
        #expect(throws: Refusal.self) { try refusing.delete(recording) }
        refusing.remove = { _ in }
        #expect(throws: CocoaError.self) { try refusing.delete(recording) }
        #expect(try store.list().count == 1)
    }

    @Test func aStoreThatCannotBeWrittenSaysSo() throws {
        // A file is where the directory must be.
        try Data().write(to: store.root.deletingLastPathComponent().appending(path: store.root.lastPathComponent))
        #expect(throws: (any Error).self) { try store.begin() }
        #expect(throws: (any Error).self) { try store.confirmNotice() }
        #expect(throws: (any Error).self) { try store.list() }
        #expect(store.recover().error != nil)
        #expect(!store.isNoticeConfirmed)
    }
}
