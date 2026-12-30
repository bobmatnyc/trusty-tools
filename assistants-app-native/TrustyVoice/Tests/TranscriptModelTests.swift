import Foundation
import os
import Testing
@testable import TrustyVoice

/// Holds every call to `words` until the test lets it go or the task is cancelled.
final class FakeWords: WordSource, @unchecked Sendable {
    private struct State {
        var file: URL?
        var downloads = 0
        var isOpen = false
        var availability = WordAvailability.ready
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    // Set before use.
    var result: Result<[TimedWord], any Error> = .success([TimedWord(text: "Hello", start: 0, end: 0.05)])
    var downloadRefusal: (any Error)?
    /// Returns its words after a cancel too, as an engine may.
    var ignoresCancel = false

    /// The file of the running call.
    var file: URL? { state.withLock { $0.file } }
    var downloads: Int { state.withLock { $0.downloads } }
    func set(_ availability: WordAvailability) { state.withLock { $0.availability = availability } }
    func letGo() { state.withLock { $0.isOpen = true } }

    func availability() async -> WordAvailability { state.withLock { $0.availability } }
    func download() async throws {
        state.withLock { $0.downloads += 1 }
        if let downloadRefusal { throw downloadRefusal }
        set(.ready)
    }
    func words(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [TimedWord] {
        state.withLock { $0.file = file }
        progress(0.5)
        while !state.withLock({ $0.isOpen }) {
            do { try await Task.sleep(for: .milliseconds(1)) } catch {
                guard ignoresCancel else { throw error }
                await Task.yield()
            }
        }
        return try result.get()
    }
}

struct FakeSpeakers: SpeakerSource {
    var result: Result<[SpeakerSegment], any Error>
    func segments(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [SpeakerSegment] {
        try result.get()
    }
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct TranscriptModelTests {
    private let store = temporaryStore()
    private let words = FakeWords()

    private func save() throws -> Recording {
        let writer = try MeetingWriter(store: store)
        try writer.append([Float](repeating: 0.5, count: 1_600))
        try writer.finish()
        return try #require(try store.list().first)
    }

    private func makeModel(speakers: (any SpeakerSource)? = nil) async -> TranscriptModel {
        let model = TranscriptModel(audio: MeetingAudio(store: store), words: words, speakers: speakers)
        await model.cleanUp()
        return model
    }

    private func exists(_ url: URL) -> Bool { FileManager.default.fileExists(atPath: url.path(percentEncoded: false)) }

    @Test func aTapMakesATranscriptThatIsStoredWithItsMeeting() async throws {
        let recording = try save()
        let sound = try Data(contentsOf: recording.chunks[0])
        let model = await makeModel(speakers: FakeSpeakers(result: .success([.init(speaker: "x", start: 0, end: 1)])))
        model.load(recording)
        await model.checkAvailability()
        #expect(model.saved[recording.id] == TranscriptModel.Saved.none)
        #expect(model.run == nil, "nothing starts by itself")
        #expect(words.file == nil)
        model.start(recording)
        try await until { model.run?.step == .words(0.5) }
        let file = try #require(words.file)
        #expect(exists(file))
        words.letGo()
        try await until { model.run == nil }
        #expect(!exists(file))
        let expected = Transcript(lines: [.init(speaker: 1, start: 0, end: 0.05, text: "Hello")], hasSpeakers: true, gaps: [])
        #expect(model.saved[recording.id] == .made(expected))
        #expect(model.notices.isEmpty)
        #expect(try Data(contentsOf: recording.chunks[0]) == sound)
        // After a restart.
        let next = await makeModel()
        next.load(recording)
        #expect(next.saved[recording.id] == .made(expected))
        #expect(try store.list() == [recording], "the transcript is no sound")
    }

    @Test func theAppNamesSpeakersFromIOS26On() {
        if #available(iOS 26, *) {
            #expect(TranscriptModel().canNameSpeakers)
        } else {
            #expect(SpeakerSources.current() == nil)
            #expect(!TranscriptModel().canNameSpeakers)
        }
    }

    @Test func withoutAnEngineForSpeakersATranscriptHasNoLabels() async throws {
        let recording = try save()
        let model = await makeModel()
        #expect(!model.canNameSpeakers)
        words.letGo()
        model.start(recording)
        try await until { model.run == nil }
        let transcript = try #require(try TranscriptStore.load(from: recording))
        #expect(!transcript.hasSpeakers)
        #expect(transcript.lines.map(\.speaker) == [nil])
    }

    @Test func theWordsAreKeptWhenTheSpeakersFail() async throws {
        let recording = try save()
        let model = await makeModel(speakers: FakeSpeakers(result: .failure(Refusal())))
        words.letGo()
        model.start(recording)
        try await until { model.run == nil }
        #expect(try TranscriptStore.load(from: recording)?.hasSpeakers == false)
        #expect(model.notices.count == 1)
    }

    @Test(arguments: [false, true])
    func aCancelSavesNothingAndIsNoFailure(ignoresCancel: Bool) async throws {
        words.ignoresCancel = ignoresCancel
        let recording = try save()
        let model = await makeModel()
        model.start(recording)
        try await until { words.file != nil }
        model.cancel()
        #expect(model.run?.isCancelling == true)
        if ignoresCancel { words.letGo() }
        try await until { model.run == nil }
        #expect(!exists(try #require(words.file)))
        #expect(try TranscriptStore.load(from: recording) == nil)
        #expect(model.notices.isEmpty)
    }

    @Test func aFailureLeavesAMessageAndTheOldTranscript() async throws {
        let recording = try save()
        let old = Transcript(words: [], segments: nil)
        try TranscriptStore.save(old, to: recording)
        words.result = .failure(Refusal())
        words.letGo()
        let model = await makeModel()
        model.start(recording)
        try await until { model.run == nil }
        #expect(model.notices.count == 1)
        #expect(!exists(try #require(words.file)))
        #expect(try TranscriptStore.load(from: recording) == old)
    }

    @Test func aDeletedMeetingTakesItsTranscriptWithIt() async throws {
        let recording = try save()
        let old = Transcript(words: [], segments: nil)
        try TranscriptStore.save(old, to: recording)
        words.ignoresCancel = true
        let model = await makeModel()
        model.load(recording)
        model.start(recording)
        try await until { words.file != nil }
        model.forget(recording)
        // The words come before the files are gone.
        words.letGo()
        try await until { model.run == nil }
        #expect(try TranscriptStore.load(from: recording) == old, "nothing is saved any more")
        try store.delete(recording)
        #expect(!exists(recording.directory))
        #expect(!exists(try #require(words.file)))
        #expect(model.saved[recording.id] == nil)
        #expect(model.notices.isEmpty)
    }

    @Test func aRecordingHasPriority() async throws {
        let recording = try save()
        let model = await makeModel()
        model.start(recording)
        try await until { words.file != nil }
        model.recordingStarted()
        try await until { model.run == nil }
        #expect(model.notices.count == 1)
        model.isRecording = { true }
        model.start(recording)
        #expect(model.run == nil)
        #expect(model.notices.count == 2)
    }

    @Test func onlyTheDownloadTapDownloads() async throws {
        let recording = try save()
        words.set(.needsDownload)
        let model = await makeModel()
        model.load(recording)
        await model.checkAvailability()
        #expect(model.availability == .needsDownload)
        #expect(words.downloads == 0)
        await model.download()
        #expect(words.downloads == 1)
        #expect(model.availability == .ready)
        #expect(model.run == nil, "a download starts no transcript")
        words.downloadRefusal = Refusal()
        await model.download()
        #expect(model.notices.count == 1)
        #expect(!model.isDownloading)
    }

    @Test func soundOfACrashedTranscriptIsRemovedAtTheNextStart() async throws {
        let recording = try save()
        let audio = MeetingAudio(store: store)
        try FileManager.default.createDirectory(at: audio.directory, withIntermediateDirectories: true)
        try Data([1]).write(to: audio.directory.appending(path: "old.wav"))
        let model = TranscriptModel(audio: audio, words: words, speakers: nil)
        model.start(recording)
        #expect(model.run == nil, "not before the cleaning")
        await model.cleanUp()
        #expect(model.isReady)
        #expect(!exists(audio.directory))
        #expect(model.notices.isEmpty)
    }

    @Test func anOldSystemGetsAReason() async {
        #expect(await NoWordSource().availability() == .unavailable(NoWordSource.reason))
        #expect(NoWordSource.reason.contains("iOS 26"))
        #expect(NoWordSource.reason.contains("Recording and playing work without it"))
        await #expect(throws: TranscriptError.self) { try await NoWordSource().download() }
    }
}

struct TranscriptStoreTests {
    private let store = temporaryStore()

    @Test func aTranscriptIsReadBackAndADamagedOneIsAnError() throws {
        let directory = try store.begin()
        try WaveFile.header(dataBytes: 0).write(to: directory.appending(path: "0001.wav"))
        let recording = try #require(try store.list().first)
        #expect(try TranscriptStore.load(from: recording) == nil)
        let transcript = Transcript(words: [TimedWord(text: "a", start: 1, end: 2)], segments: nil,
                                    gaps: [AudioGap(start: 3, end: nil)])
        try TranscriptStore.save(transcript, to: recording)
        #expect(try TranscriptStore.load(from: recording) == transcript)
        // The directory keeps all its files out of the backup.
        #expect(try URL(filePath: directory.path(percentEncoded: false))
            .resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
        try Data([1]).write(to: directory.appending(path: TranscriptStore.name))
        #expect(throws: (any Error).self) { try TranscriptStore.load(from: recording) }
        try store.delete(recording)
        #expect(throws: (any Error).self, "it never brings a deleted meeting back") { try TranscriptStore.save(transcript, to: recording) }
    }
}
