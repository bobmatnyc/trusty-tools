import Foundation
import os
import Testing
@testable import TrustyVoice

/// Runs until its task is cancelled.
private final class HeldSpeakers: SpeakerSource {
    private let state = OSAllocatedUnfairLock(initialState: URL?.none)
    var file: URL? { state.withLock { $0 } }
    func segments(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [SpeakerSegment] {
        state.withLock { $0 = file }
        progress(0.5)
        while true { try await Task.sleep(for: .milliseconds(1)) }
    }
}

/// Goes on after a cancel, as an engine may, until the test lets it go.
private final class StubbornSpeakers: SpeakerSource {
    private let isOpen = OSAllocatedUnfairLock(initialState: false)
    func letGo() { isOpen.withLock { $0 = true } }
    func segments(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [SpeakerSegment] {
        progress(0.5)
        while !isOpen.withLock({ $0 }) {
            // After a cancel the sleep ends at once.
            try? await Task.sleep(for: .milliseconds(1))
            await Task.yield()
        }
        return [SpeakerSegment(speaker: "S1", start: 0, end: 1)]
    }
}

private func exists(_ url: URL) -> Bool { FileManager.default.fileExists(atPath: url.path(percentEncoded: false)) }

/// An empty directory that the test removes.
private func temporaryDirectory() throws -> URL {
    let url = URL.temporaryDirectory.appending(path: "speakers-\(UUID().uuidString)", directoryHint: .isDirectory)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

@MainActor @Suite(.timeLimit(.minutes(1)))
struct SpeakerTranscriptTests {
    private let store = temporaryStore()
    private let words = FakeWords()

    private func save() throws -> Recording {
        let writer = try MeetingWriter(store: store)
        try writer.append([Float](repeating: 0.5, count: 1_600))
        try writer.finish()
        return try #require(try store.list().first)
    }

    private func makeModel(_ speakers: any SpeakerSource) async -> TranscriptModel {
        let model = TranscriptModel(audio: MeetingAudio(store: store), words: words, speakers: speakers)
        await model.cleanUp()
        words.letGo()
        return model
    }

    @Test func twoVoicesGetTwoLabels() async throws {
        let recording = try save()
        words.result = .success([.init(text: "Hello", start: 0, end: 1), .init(text: " Hi", start: 2, end: 3)])
        let model = await makeModel(FakeSpeakers(result: .success([
            .init(speaker: "S2", start: 0, end: 1.5), .init(speaker: "S1", start: 1.5, end: 3),
        ])))
        model.start(recording)
        try await until { model.run == nil }
        let transcript = try #require(try TranscriptStore.load(from: recording))
        #expect(transcript.lines.map { $0.heading(hasSpeakers: transcript.hasSpeakers) } == [
            "Speaker 1, \(timeText(0))", "Speaker 2, \(timeText(2))",
        ])
        #expect(transcript.unlabelledWords == nil)
        #expect(model.saved[recording.id] == .made(transcript))
        #expect(model.notices.isEmpty)
    }

    /// The first model is the app that iOS ends: its step for the speakers never does.
    @Test func anAppThatEndsWhileTheSpeakersAreToldApartKeepsTheWords() async throws {
        let recording = try save()
        let ended = await makeModel(HeldSpeakers())
        ended.start(recording)
        try await until { ended.run?.step == .speakers(0.5) }
        let stored = try #require(try TranscriptStore.load(from: recording))
        #expect(stored.lines.map(\.text) == ["Hello"])
        #expect(!stored.hasSpeakers)

        let unused = FakeWords()
        let next = TranscriptModel(audio: MeetingAudio(store: store), words: unused,
                                   speakers: FakeSpeakers(result: .success([.init(speaker: "S1", start: 0, end: 1)])))
        await next.cleanUp()
        next.load(recording)
        #expect(next.saved[recording.id] == .made(stored))
        #expect(stored.labelNote?.contains("speaker labels are missing") == true)
        #expect(next.run == nil, "nothing starts by itself")
        next.addSpeakers(to: recording)
        try await until { next.run == nil }
        #expect(unused.file == nil, "the words are not made again")
        let labelled = try #require(try TranscriptStore.load(from: recording))
        #expect(labelled == Transcript(lines: [.init(speaker: 1, start: 0, end: 0.05, text: "Hello")], hasSpeakers: true, gaps: []))
        #expect(labelled.labelNote == nil)
        #expect(next.notices.isEmpty)
        ended.cancel()
        try await until { ended.run == nil }
    }

    @Test(arguments: [false, true])
    func aCancelWithTheSpeakersPutsTheEarlierTranscriptBack(isReadable: Bool) async throws {
        let recording = try save()
        let old = Transcript(words: [.init(text: "Old", start: 0, end: 1)], segments: [])
        if isReadable { try TranscriptStore.save(old, to: recording) } else { try TranscriptStore.restore(Data([1]), to: recording) }
        let before = try TranscriptStore.contents(of: recording)
        let model = await makeModel(HeldSpeakers())
        model.load(recording)
        model.start(recording)
        try await until { model.run?.step == .speakers(0.5) }
        #expect(try TranscriptStore.contents(of: recording) != before)
        model.cancel()
        try await until { model.run == nil }
        #expect(try TranscriptStore.contents(of: recording) == before)
        #expect(model.saved[recording.id] == (isReadable ? .made(old) : .unreadable))
        #expect(model.notices.isEmpty)
    }

    /// iOS can end the app while the engine still runs after a cancel, so nothing may wait for its end.
    @Test(arguments: [false, true], [false, true])
    func theEarlierTranscriptIsBackWhenCancelReturns(hasEarlier: Bool, byRecording: Bool) async throws {
        let recording = try save()
        if hasEarlier {
            try TranscriptStore.save(Transcript(words: [.init(text: "Old", start: 0, end: 1)],
                                                segments: [.init(speaker: "S1", start: 0, end: 1)]), to: recording)
        }
        let before = try TranscriptStore.contents(of: recording)
        #expect((before != nil) == hasEarlier)
        let speakers = StubbornSpeakers()
        let model = await makeModel(speakers)
        model.start(recording)
        try await until { model.run?.step == .speakers(0.5) }
        #expect(try TranscriptStore.contents(of: recording) != before, "the new words are stored")
        if byRecording { model.recordingStarted() } else { model.cancel() }
        // No `await` since the cancel, and the engine runs until `letGo`.
        let atOnce = Result { try TranscriptStore.contents(of: recording) }
        #expect(model.run?.isCancelling == true, "the engine still runs")
        speakers.letGo()
        try await until { model.run == nil }
        #expect(try atOnce.get() == before, "when the cancel returned")
        #expect(try TranscriptStore.contents(of: recording) == before, "after the end of the engine")
    }

    @Test func aFailedOrCancelledLabelStepKeepsTheStoredWords() async throws {
        let recording = try save()
        let failing = await makeModel(FakeSpeakers(result: .failure(Refusal())))
        failing.start(recording)
        try await until { failing.run == nil }
        let stored = try #require(try TranscriptStore.load(from: recording))
        #expect(stored.unlabelledWords?.map(\.text) == ["Hello"])
        let model = await makeModel(HeldSpeakers())
        model.load(recording)
        model.addSpeakers(to: recording)
        try await until { model.run?.step == .speakers(0.5) }
        model.cancel()
        try await until { model.run == nil }
        #expect(try TranscriptStore.load(from: recording) == stored)
        #expect(model.saved[recording.id] == .made(stored))
        #expect(model.notices.isEmpty)
    }

    @Test func aMeetingDeletedWithTheSpeakersStaysDeleted() async throws {
        let recording = try save()
        try TranscriptStore.save(Transcript(words: [], segments: nil), to: recording)
        let model = await makeModel(HeldSpeakers())
        model.start(recording)
        try await until { model.run?.step == .speakers(0.5) }
        model.forget(recording)
        try store.delete(recording)
        try await until { model.run == nil }
        #expect(!exists(recording.directory))
        #expect(model.saved[recording.id] == nil)
        #expect(model.notices.isEmpty)
    }

    /// A reader sees the text without labels or the one with them, and nothing else.
    @Test func theStoredFileIsNeverHalfWritten() async throws {
        let recording = try save()
        let words = (0..<5_000).map { TimedWord(text: " word", start: Double($0), end: Double($0) + 0.5) }
        var unlabelled = Transcript(words: words, segments: nil)
        unlabelled.unlabelledWords = words
        let labelled = Transcript(words: words, segments: [.init(speaker: "S1", start: 0, end: 5_000)])
        try TranscriptStore.save(unlabelled, to: recording)
        let reader = Task.detached { [unlabelled] in
            var reads = 0
            while !Task.isCancelled || reads == 0 {
                let found = try TranscriptStore.load(from: recording)
                guard found == unlabelled || found == labelled else { return false }
                reads += 1
            }
            return true
        }
        for _ in 0..<30 {
            try TranscriptStore.save(labelled, to: recording)
            try TranscriptStore.save(unlabelled, to: recording)
            await Task.yield()
        }
        reader.cancel()
        #expect(try await reader.value)
    }

    @Test(arguments: [false, true])
    func aCancelOrARecordingStopsTheSpeakers(byRecording: Bool) async throws {
        let recording = try save()
        let speakers = HeldSpeakers()
        let model = await makeModel(speakers)
        model.start(recording)
        try await until { model.run?.step == .speakers(0.5) }
        let file = try #require(speakers.file)
        #expect(exists(file))
        if byRecording { model.recordingStarted() } else { model.cancel() }
        try await until { model.run == nil }
        #expect(!exists(file), "no sound stays")
        #expect(try TranscriptStore.load(from: recording) == nil)
        #expect(model.notices.count == (byRecording ? 1 : 0))
    }

    @available(iOS 26, *)
    @Test func missingModelsKeepTheWordsAndSaySo() async throws {
        let recording = try save()
        let empty = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: empty) }
        var models = SpeakerModels()
        models.directory = empty
        let model = await makeModel(FluidSpeakerSource(models: models))
        model.start(recording)
        try await until { model.run == nil }
        let transcript = try #require(try TranscriptStore.load(from: recording))
        #expect(!transcript.hasSpeakers)
        #expect(transcript.lines.map(\.text) == ["Hello"])
        #expect(model.notices.count == 1)
        #expect(model.notices.first?.text.contains("The speaker model in this app is missing") == true)
        #expect(!exists(try #require(words.file)))
        #expect(try FileManager.default.contentsOfDirectory(atPath: empty.path(percentEncoded: false)).isEmpty, "nothing was fetched")
    }
}

struct SpeakerModelsTests {
    @Test func theBundledModelsAreTheReviewedOnes() throws {
        let models = SpeakerModels()
        try models.verify()
        let list = try String(contentsOf: models.checksums, encoding: .utf8).split(separator: "\n")
        #expect(list.count == 21)
    }

    @Test(arguments: ["Embedding.mlmodelc/weights/weight.bin", "Segmentation.mlmodelc/model.mil", "plda-parameters.json"])
    func aDamagedOrMissingFileIsFound(path: String) throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        var models = SpeakerModels()
        let copy = directory.appending(path: "SpeakerModels", directoryHint: .isDirectory)
        try FileManager.default.copyItem(at: models.directory, to: copy)
        models.directory = copy
        try models.verify()
        let file = copy.appending(path: path)
        var data = try Data(contentsOf: file)
        data[data.count / 2] ^= 1
        try data.write(to: file)
        #expect(throws: TranscriptError.speakerModels) { try models.load() }
        try FileManager.default.removeItem(at: file)
        #expect(throws: TranscriptError.speakerModels) { try models.load() }
    }

    @Test func withoutChecksumsNoModelIsLoaded() throws {
        var models = SpeakerModels()
        models.checksums = .temporaryDirectory.appending(path: "none-\(UUID().uuidString)")
        #expect(throws: TranscriptError.speakerModels) { try models.load() }
    }

    /// An old Xcode ignores the trait in the project and would add text-to-speech and a prebuilt binary.
    @Test func thePackageHasNoTextToSpeech() {
        #expect(Bundle.main.url(forResource: "FluidAudio_LuxTtsG2pResources", withExtension: "bundle") == nil)
    }
}

struct WaveSamplesTests {
    private func file(_ data: Data) throws -> URL {
        let url = URL.temporaryDirectory.appending(path: "samples-\(UUID().uuidString).wav")
        try data.write(to: url)
        return url
    }

    @Test func itReadsAnyPartAndStopsAtTheEnd() throws {
        let sound: [Float] = [0, 0.25, -0.5, 1, -1]
        let url = try file(WaveFile.header(dataBytes: 10) + WaveFile.pcm(sound))
        defer { try? FileManager.default.removeItem(at: url) }
        let samples = try WaveSamples(url)
        #expect(samples.sampleCount == 5)
        func read(_ offset: Int, _ count: Int) throws -> [Float] {
            var part = [Float](repeating: 9, count: count)
            try part.withUnsafeMutableBufferPointer {
                try samples.copySamples(into: try #require($0.baseAddress), offset: offset, count: count)
            }
            return part
        }
        for (found, expected) in zip(try read(0, 5), sound) { #expect(abs(found - expected) < 0.001) }
        let end = try read(3, 4)
        #expect(abs(end[0] - 1) < 0.001 && abs(end[1] + 1) < 0.001)
        #expect(end.suffix(2) == [9, 9], "nothing is written after the end")
        #expect(try read(5, 1) == [9])
    }

    /// Only the format that this app writes is read.
    @Test func anotherFormatIsAnError() throws {
        var stereo = WaveFile.header(dataBytes: 4)
        stereo[22] = 2
        for data in [stereo + Data(count: 4), WaveFile.header(dataBytes: 8) + Data(count: 4), WaveFile.header(dataBytes: 0), Data([1])] {
            let url = try file(data)
            defer { try? FileManager.default.removeItem(at: url) }
            #expect(throws: TranscriptError.noSound) { try WaveSamples(url) }
        }
    }
}
