import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

struct RollingSegmentsTests {
    private func word(_ text: String, _ start: Double, _ end: Double) -> RollingWord { RollingWord(text: text, start: start, end: end) }

    @Test func aPauseEndsASegment() {
        var segments = RollingSegments(RollingRules(windowLimit: 15))
        let first = segments.add([word("one", 0, 0.5), word("two", 0.6, 1), word("three", 2, 2.5)], next: 2.6).map(\.segment)
        #expect(first == [Segment(id: 1, start: 0, end: 1, text: "one two")])
        #expect(segments.unclosed.map(\.text) == ["three"])
        // The next word is far away.
        #expect(segments.add([], next: 4).map(\.segment) == [Segment(id: 2, start: 2, end: 2.5, text: "three")])
        #expect(segments.add([], next: nil).isEmpty)
    }

    @Test func speechWithoutAPauseIsStillCut() {
        var segments = RollingSegments(RollingRules(windowLimit: 15))
        let words = (0..<100).map { word("w\($0)", Double($0) * 0.5, Double($0) * 0.5 + 0.5) }
        let closed = segments.add(words, next: nil).map(\.segment)
        #expect(closed.map(\.id) == [1, 2, 3])
        #expect(closed.allSatisfy { $0.end - $0.start <= 20 })
        #expect(closed.map(\.text).joined(separator: " ") == words.text)
    }
}

@MainActor struct RollingEarTests {
    @Test func silenceNeverReachesTheEngine() async throws {
        let engine = FakeTimedRecognizer([("Thanks", 0, 1)])
        let quiet = try await RollingEar(recognizer: engine).words(of: [Float](repeating: 0.002, count: 32_000), from: 0)
        #expect(quiet.isEmpty)
        #expect(engine.passes.isEmpty)
    }

    @Test func aWordInSilenceIsLeftOutAndAWordAtItsEdgeStays() async throws {
        let engine = FakeTimedRecognizer()
        engine.change = { _, _ in [("real", 0.2, 0.8), ("near", 1.1, 1.3), ("invented", 2, 3)] }
        let sound = FakeTimedRecognizer.sound(seconds: 4, silence: [1..<4])
        let words = try await RollingEar(recognizer: engine).words(of: sound, from: 10)
        #expect(words.map(\.text) == ["real", "near"])
        #expect(words.first?.start == 10.2)
    }

    @Test func wrongTimesLoseNoWord() async throws {
        let engine = FakeTimedRecognizer()
        engine.change = { _, _ in [("a", 0.5, 0.2), ("b", .nan, 1), (" ", 1, 2), ("c", 90, 99), ("d", 1, 1.5)] }
        let words = try await RollingEar(recognizer: engine).words(of: FakeTimedRecognizer.sound(seconds: 2), from: 0)
        #expect(words.map(\.text) == ["a", "b", "c", "d"])
        #expect(words.map(\.isTimed) == [true, false, true, true])
        #expect(words.allSatisfy { $0.start <= $0.end && $0.end <= 2 })
        #expect(zip(words, words.dropFirst()).allSatisfy { $0.start <= $1.start })
    }

    @Test func aShortSoundIsFilledUp() async throws {
        let engine = FakeTimedRecognizer([("a", 0, 0.1)])
        let short = try await RollingEar(recognizer: engine).words(of: FakeTimedRecognizer.sound(seconds: 0.1), from: 0)
        #expect(short.count == 1)
        #expect(engine.lengths == [4_800])
    }
}

struct RollingSoundTests {
    @Test func itGivesBackEverySampleAndLeavesNoFile() async throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "RollingSoundTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let sound = try RollingSound(in: folder)
        #expect(try FileManager.default.contentsOfDirectory(atPath: folder.path).isEmpty)
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        let reading = Task { await sound.take(audio) }
        microphone.yield([0.1, 0.2, 0.3])
        #expect(try await sound.wait(for: 3).count == 3)
        #expect(await !sound.isEnded)
        microphone.yield([0.4])
        microphone.finish()
        await reading.value
        let end = try await sound.wait(for: 99)
        #expect(end.count == 4 && end.isEnded)
        #expect(try await sound.samples(1..<4) == [0.2, 0.3, 0.4])
        await #expect(throws: (any Error).self) { try await sound.samples(2..<9) }
    }

    @Test func aFileThatCannotBeDeletedIsNotUsed() {
        var place: URL?
        #expect(throws: CocoaError.self) {
            try RollingSound { url in
                place = url
                throw CocoaError(.fileWriteNoPermission)
            }
        }
        #expect(place != nil)
        if let place { try? FileManager.default.removeItem(at: place) }
    }

    /// The microphone gave it before Stop.
    @Test func whatTheStreamHoldsAtACancelIsKept() async throws {
        let sound = try RollingSound()
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        for _ in 0..<100 { microphone.yield([0.5]) }
        let reading = Task { await sound.take(audio) }
        reading.cancel()
        await reading.value
        #expect(await sound.count == 100)
    }
}
