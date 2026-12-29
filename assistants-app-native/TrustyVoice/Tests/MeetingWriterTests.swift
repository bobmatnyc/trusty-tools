import AVFAudio
import Foundation
import os
import Testing
@testable import TrustyVoice

/// A real file that refuses one kind of call, like a full or broken disk.
final class RefusingFile: ChunkFile {
    enum Call: CaseIterable { case create, append, save, finish }
    private let file: WaveFile
    private let refused: Call
    /// Calls to `append` that still work.
    private var good: Int

    init(_ url: URL, refuses call: Call, after good: Int = 0) throws {
        if call == .create { throw Refusal() }
        file = try WaveFile(creating: url)
        refused = call
        self.good = good
    }

    func append(_ data: Data) throws {
        if refused == .append {
            guard good > 0 else {
                // A full disk can still take a part.
                try file.append(data.prefix(3))
                throw Refusal()
            }
            good -= 1
        }
        try file.append(data)
    }
    func save(dataBytes: Int) throws {
        if refused == .save { throw Refusal() }
        try file.save(dataBytes: dataBytes)
    }
    func finish(dataBytes: Int) throws {
        if refused == .finish { throw Refusal() }
        try file.finish(dataBytes: dataBytes)
    }
}

struct MeetingWriterTests {
    private let store = temporaryStore()
    private let second = [Float](repeating: 0.5, count: WaveFile.sampleRate)

    private func lengths() throws -> [Int64] {
        try #require(try store.list().first).chunks.map { try AVAudioFile(forReading: $0).length }
    }

    @Test func theSoundIsSplitWithoutALossAtTheSeam() throws {
        let writer = try MeetingWriter(store: store, framesPerFile: 4)
        try writer.append([0, 0.1, 0.2])
        try writer.append([0.3, 0.4, 0.5, 0.6, 0.7, 0.8])
        try writer.finish()
        #expect(writer.frames == 9)
        let recording = try #require(try store.list().first)
        #expect(!recording.isUnfinished)
        #expect(recording.chunks.map(\.lastPathComponent) == ["0001.wav", "0002.wav", "0003.wav"])
        var samples: [Float] = []
        for url in recording.chunks {
            let file = try AVAudioFile(forReading: url)
            let buffer = try #require(AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: 16))
            try file.read(into: buffer)
            let data = try #require(buffer.floatChannelData)
            samples += UnsafeBufferPointer(start: data[0], count: Int(buffer.frameLength))
        }
        #expect(samples.count == 9)
        for (index, sample) in samples.enumerated() { #expect(abs(sample - Float(index) / 10) < 0.001) }
    }

    /// The writer is never finished, as after a kill. Nothing is repaired here.
    @Test func whileItRecordsEarlierFilesAndTheLastSaveArePlayable() throws {
        let writer = try MeetingWriter(store: store, framesPerFile: 3 * WaveFile.sampleRate)
        for _ in 0..<6 { try writer.append(second) }
        #expect(try lengths() == [48_000, 48_000])
        for _ in 0..<2 { try writer.append(second) }
        #expect(try lengths() == [48_000, 48_000, 32_000], "saved every two seconds")
        try writer.append([0.5])
        try writer.save()
        #expect(try lengths().last == 32_001, "saved for a pause")
        #expect(try store.list().first?.isUnfinished == true)
    }

    @Test func aRecordingWithoutSoundLeavesNoFiles() throws {
        try MeetingWriter(store: store).finish()
        #expect(try store.list().isEmpty)
    }

    /// Every refused call comes out as an error, and the sound before it can be played afterwards.
    @Test(arguments: RefusingFile.Call.allCases)
    func aRefusedCallIsAnErrorAndKeepsTheSound(_ call: RefusingFile.Call) throws {
        let isFirst = OSAllocatedUnfairLock(initialState: true)
        let writer = try MeetingWriter(store: store, framesPerFile: WaveFile.sampleRate * 3) { url in
            // The first file is good.
            if isFirst.withLock({ (first: inout Bool) -> Bool in defer { first = false }; return first }) { return try WaveFile(creating: url) }
            return try RefusingFile(url, refuses: call, after: 1)
        }
        for _ in 0..<3 { try writer.append(second) }
        #expect(throws: Refusal.self) {
            for _ in 0..<2 { try writer.append(second) }
            try writer.finish()
        }
        // What the recorder does after an error.
        try? writer.finish()
        #expect(try store.list().first?.isUnfinished == (call == .create || call == .finish), "a damaged file is looked at again")
        #expect(store.recover().error == nil)
        let expected: [Int64] = switch call {
        case .create: [48_000]
        case .append: [48_000, 16_000]
        case .save, .finish: [48_000, 32_000]
        }
        #expect(try lengths() == expected)
        #expect(try store.list().first?.isUnfinished == false)
    }

    @Test func aStoreThatCannotCloseTheRecordingIsAnError() throws {
        var refusing = store
        refusing.remove = { _ in throw Refusal() }
        let writer = try MeetingWriter(store: refusing)
        try writer.append(second)
        #expect(throws: Refusal.self) { try writer.finish() }
        #expect(try store.list().first?.isUnfinished == true)
    }

    /// The simulator has no protection classes, so the class that the system reports is played.
    @Test func aFileWithAnotherProtectionClassTakesNoSound() throws {
        for reported in [URLFileProtection.completeUntilFirstUserAuthentication, .complete, URLFileProtection.none, nil]
            as [URLFileProtection?] {
            let writer = try MeetingWriter(store: store) {
                try WaveFile(creating: $0, isEnforced: true, protection: { _ in reported })
            }
            #expect(throws: WaveFile.NotProtected.self) { try writer.append(second) }
            #expect(writer.frames == 0)
        }
        let writer = try MeetingWriter(store: store) {
            try WaveFile(creating: $0, isEnforced: true, protection: { _ in .completeUnlessOpen })
        }
        try writer.append(second)
        try writer.finish()
        #expect(writer.frames == WaveFile.sampleRate)
    }

    @Test func anHourIs115Megabytes() {
        #expect(WaveFile.sampleRate * WaveFile.bytesPerFrame * 3_600 == 115_200_000)
        #expect(MeetingWriter.framesPerFile * WaveFile.bytesPerFrame == 9_600_000)
    }

    @Test func loudAndBrokenSamplesStayInRange() {
        #expect(WaveFile.pcm([2, -2, .nan]) == Data([0xFF, 0x7F, 0x01, 0x80, 0, 0]))
    }
}
