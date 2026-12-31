import AVFAudio
import Foundation
import os
import Testing
@testable import TrustyVoice

/// Each file of these recordings holds 4 frames. The value of a sample is its place, from 1.
@Suite(.timeLimit(.minutes(1)))
struct MeetingAudioTests {
    private let store = temporaryStore()
    private var audio: MeetingAudio {
        var audio = MeetingAudio(store: store)
        audio.framesPerFile = 4
        return audio
    }
    private func time(_ frames: Int) -> Double { Double(frames) / Double(WaveFile.sampleRate) }

    private func pcm(_ values: [Int16]) -> Data {
        values.reduce(into: Data()) { data, value in withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) } }
    }

    private func record(frames: Int) throws -> Recording {
        let directory = try store.begin()
        for first in stride(from: 1, through: frames, by: 4) {
            let sound = pcm((first...min(first + 3, frames)).map(Int16.init))
            try (WaveFile.header(dataBytes: sound.count) + sound)
                .write(to: directory.appending(path: String(format: "%04d.wav", (first + 3) / 4)))
        }
        try store.finish(directory)
        return try #require(try store.list().first)
    }

    private func relisted() throws -> Recording { try #require(try store.list().first) }

    private func joined(_ recording: Recording) async throws -> (samples: [Int16], gaps: [AudioGap]) {
        try await audio.withWholeFile(of: recording, progress: { _ in }) { url, gaps in
            let data = try Data(contentsOf: url)
            let sound = data.dropFirst(WaveFile.headerBytes)
            #expect(data.prefix(WaveFile.headerBytes) == WaveFile.header(dataBytes: sound.count))
            #expect(try AVAudioFile(forReading: url).length == sound.count / 2)
            let bytes = [UInt8](sound)
            let samples = stride(from: 0, to: bytes.count, by: 2).map { Int16(bytes[$0]) | Int16(bytes[$0 + 1]) << 8 }
            return (samples, gaps)
        }
    }

    private func leftovers() -> [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: audio.directory.path(percentEncoded: false))) ?? []
    }

    @Test func theFilesAreJoinedInOrderWithoutALoss() async throws {
        let recording = try record(frames: 10)
        let before = try recording.chunks.map { try Data(contentsOf: $0) }
        let result = try await joined(recording)
        #expect(result.samples == Array(1...10))
        #expect(result.gaps.isEmpty)
        #expect(try recording.chunks.map { try Data(contentsOf: $0) } == before, "the recording is only read")
        #expect(leftovers().isEmpty)
        #expect(try store.list().count == 1, "the work directory is no recording")
    }

    @Test func missingFilesBecomeSilenceAndLaterTimesStay() async throws {
        let recording = try record(frames: 14)
        try FileManager.default.removeItem(at: recording.chunks[1])
        // Gone only after the list was made.
        let listed = try relisted()
        try FileManager.default.removeItem(at: recording.chunks[2])
        let result = try await joined(listed)
        #expect(result.samples == [1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 13, 14])
        #expect(result.gaps == [AudioGap(start: time(4), end: time(12))], "two files, one gap")
    }

    @Test func theFirstFileCanBeMissing() async throws {
        let recording = try record(frames: 6)
        try FileManager.default.removeItem(at: recording.chunks[0])
        let result = try await joined(try relisted())
        #expect(result.samples == [0, 0, 0, 0, 5, 6])
        #expect(result.gaps == [AudioGap(start: 0, end: time(4))])
    }

    /// Two frames and half of the third are left.
    @Test func aShortenedFileKeepsItsGoodPart() async throws {
        let recording = try record(frames: 6)
        try Data(contentsOf: recording.chunks[0]).prefix(WaveFile.headerBytes + 5).write(to: recording.chunks[0])
        let result = try await joined(try relisted())
        #expect(result.samples == [1, 2, 0, 0, 5, 6])
        #expect(result.gaps == [AudioGap(start: time(2), end: time(4))])
    }

    @Test func aFileWithAForeignHeaderIsNotRead() async throws {
        let recording = try record(frames: 6)
        var data = try Data(contentsOf: recording.chunks[0])
        data[0] = 0
        try data.write(to: recording.chunks[0])
        let result = try await joined(recording)
        #expect(result.samples == [0, 0, 0, 0, 5, 6])
        #expect(result.gaps == [AudioGap(start: 0, end: time(4))])
    }

    @Test func aDamagedEndIsReportedWithoutALength() async throws {
        let recording = try record(frames: 8)
        try Data(contentsOf: recording.chunks[1]).prefix(WaveFile.headerBytes + 4).write(to: recording.chunks[1])
        let result = try await joined(try relisted())
        #expect(result.samples == [1, 2, 3, 4, 5, 6])
        #expect(result.gaps == [AudioGap(start: time(6), end: nil)])
    }

    /// 10 frames in 3 files, as the app writes them.
    private func written(isFinished: Bool = true) throws -> Recording {
        let writer = try MeetingWriter(store: store, framesPerFile: 4)
        try writer.append([Float](repeating: 0.5, count: 10))
        if isFinished { try writer.finish() } else { #expect(store.recover().error == nil) }
        let recording = try relisted()
        #expect(recording.chunks.count == 3)
        #expect(!recording.isUnfinished)
        return recording
    }

    @Test func filesThatAreMissingAtTheEndAreReported() async throws {
        let recording = try written()
        #expect(try await joined(recording).gaps.isEmpty)
        try FileManager.default.removeItem(at: recording.chunks[2])
        var result = try await joined(try relisted())
        #expect(result.samples.count == 8)
        #expect(result.gaps == [AudioGap(start: time(8), end: nil)])
        // The file before it is no longer the end, so it must be full.
        try Data(contentsOf: recording.chunks[1]).prefix(WaveFile.headerBytes + 4).write(to: recording.chunks[1])
        result = try await joined(try relisted())
        #expect(result.samples.count == 8)
        #expect(result.gaps == [AudioGap(start: time(6), end: nil)])
    }

    @Test func anUnknownEndIsNotClaimedToBeMissing() async throws {
        let recovered = try written(isFinished: false)
        #expect(try MeetingStore.fileCount(in: recovered.directory) == nil)
        try FileManager.default.removeItem(at: recovered.chunks[2])
        #expect(try await joined(try relisted()).gaps.isEmpty)
        try store.delete(recovered)
        // Closed without a count, like one from an older version.
        let old = try record(frames: 10)
        try FileManager.default.removeItem(at: old.chunks[2])
        #expect(try await joined(try relisted()).gaps.isEmpty)
    }

    /// A directory is where the count must be.
    @Test func aCountThatCannotBeWrittenDoesNotHarmTheRecording() throws {
        let writer = try MeetingWriter(store: store, framesPerFile: 4)
        try writer.append([Float](repeating: 0.5, count: 10))
        let directory = store.root.appending(path: writer.id)
        try FileManager.default.createDirectory(at: directory.appending(path: "file-count"), withIntermediateDirectories: false)
        try writer.finish()
        let recording = try relisted()
        #expect(!recording.isUnfinished)
        #expect(try recording.chunks.map { try AVAudioFile(forReading: $0).length } == [4, 4, 2])
    }

    @Test func withoutAnySoundThereIsAnError() async throws {
        let recording = try record(frames: 4)
        try FileManager.default.removeItem(at: recording.chunks[0])
        await #expect(throws: TranscriptError.noSound) { try await joined(recording) }
        #expect(leftovers().isEmpty)
    }

    /// A locked device answers like this. It must not count as damage.
    @Test func aFileThatMayNotBeReadNowStopsTheTranscript() async throws {
        let recording = try record(frames: 6)
        let path = recording.chunks[1].path(percentEncoded: false)
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: path)
        await #expect(throws: TranscriptError.locked) { try await joined(recording) }
        #expect(leftovers().isEmpty)
    }

    @Test func theFileGoesAwayAfterAFailureAndACancel() async throws {
        let recording = try record(frames: 6)
        await #expect(throws: Refusal.self) {
            try await audio.withWholeFile(of: recording, progress: { _ in }) { url, _ in
                #expect(FileManager.default.fileExists(atPath: url.path(percentEncoded: false)))
                throw Refusal()
            }
        }
        #expect(leftovers().isEmpty)
        let isInBody = OSAllocatedUnfairLock(initialState: false)
        let task = Task { [audio] in
            try await audio.withWholeFile(of: recording, progress: { _ in }) { _, _ in
                isInBody.withLock { $0 = true }
                try await Task.sleep(for: .seconds(3_600))
            }
        }
        try await until { isInBody.withLock { $0 } }
        #expect(leftovers().count == 1)
        task.cancel()
        await #expect(throws: CancellationError.self) { try await task.value }
        #expect(leftovers().isEmpty)
    }

    /// A copy of other people's voices that stays is not hidden from the user.
    @Test func aFileThatCannotBeRemovedIsAnError() async throws {
        let recording = try record(frames: 6)
        var audio = audio
        audio.remove = { _ in throw Refusal() }
        await #expect(throws: Refusal.self) { try await audio.withWholeFile(of: recording, progress: { _ in }) { _, _ in } }
        #expect(leftovers().count == 1)
        try self.audio.removeLeftovers()
        #expect(leftovers().isEmpty)
        try self.audio.removeLeftovers()
    }

    /// The first file is copied in ten parts. Each second has its own value, so a lost or repeated part shows.
    @Test func aRealLengthIsCopiedInParts() async throws {
        let writer = try MeetingWriter(store: store)
        for second in 0..<310 { try writer.append([Float](repeating: Float(second) / 1_000, count: WaveFile.sampleRate)) }
        try writer.finish()
        let recording = try relisted()
        #expect(recording.chunks.count == 2)
        let sound = try recording.chunks.reduce(into: Data()) { $0 += try Data(contentsOf: $1).dropFirst(WaveFile.headerBytes) }
        let parts = OSAllocatedUnfairLock(initialState: [Double]())
        let (isSame, gaps) = try await MeetingAudio(store: store)
            .withWholeFile(of: recording, progress: { part in parts.withLock { $0.append(part) } }) { url, gaps in
                (try Data(contentsOf: url).dropFirst(WaveFile.headerBytes) == sound, gaps)
            }
        #expect(isSame)
        #expect(gaps.isEmpty)
        #expect(parts.withLock { $0 } == [0.5, 1])
    }
}
