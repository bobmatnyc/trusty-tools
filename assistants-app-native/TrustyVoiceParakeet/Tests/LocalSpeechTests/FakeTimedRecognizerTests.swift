import LocalSpeech
import LocalSpeechFakes
import Testing

/// The fake must hear what lies in the sound, or the tests of the rolling text prove nothing.
@MainActor struct FakeTimedRecognizerTests {
    @Test func itHearsTheWordsOfItsPart() async throws {
        let engine = FakeTimedRecognizer([("one", 0.5, 1), ("two", 2, 2.5), ("three", 3, 4)])
        let sound = FakeTimedRecognizer.sound(seconds: 5)
        let heard = try await engine.words(of: Array(sound[16_000..<56_000]))
        #expect(heard.map(\.text) == ["two", "piece"])
        #expect(heard.map(\.start) == [1, 2])
        #expect(heard.map(\.end) == [1.5, 2.5])
        #expect(engine.passes == [1...3.5])
    }

    @Test func itKnowsItsPlaceAfterSilenceAndAtTheEnd() async throws {
        let engine = FakeTimedRecognizer([("late", 499, 499.5)])
        let sound = FakeTimedRecognizer.sound(seconds: 500, silence: [490..<498])
        let heard = try await engine.words(of: Array(sound[(495 * 16_000)...]))
        #expect(heard.map(\.start) == [4])
        let silent = try await engine.words(of: [Float](repeating: 0, count: 16_000))
        #expect(silent.isEmpty)
        #expect(engine.passes == [495...500, nil])
    }
}
