import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing
@testable import VoiceMacCore

/// Gives one answer for each sound.
private struct FixedRecognizer: Recognizer {
    let minimumSamples = 0
    let answer: Recognition
    func load(from folder: URL) async throws {}
    func unload() async {}
    func text(of samples: [Float]) async throws -> String { answer.text }
    func recognition(of samples: [Float]) async throws -> Recognition { answer }
}

@MainActor struct RecognitionNumbersTests {
    /// Kept for the whole test: its end deletes the files.
    let model = TemporaryModel()

    private func transcript(of answer: Recognition) async throws -> Transcript {
        try await model.store.download { _ in }
        let engine = ModelTranscriber(store: model.store, recognizer: FixedRecognizer(answer: answer), log: FakeLog()) { _, take in
            _ = take([0.1, 0.1])
            return true
        }
        try await engine.prepare()
        try await engine.begin(FakeSound(), broke: {})
        return await engine.finish()
    }

    /// Each number has its own value, so that no two can be exchanged on the way.
    @Test func theNumbersReachTheTranscript() async throws {
        let numbers = RecognitionNumbers(loudest: 0.012, background: 0.001, noSpeech: 0.2, meanLogProbability: -0.4,
                                         compression: 1.3, temperature: 0.6)
        let found = try await transcript(of: Recognition("Yes.", numbers: numbers))
        #expect(found == Transcript(text: "Yes.", isComplete: true, numbers: numbers))
        #expect(found.numbers.loudest == 0.012 && found.numbers.background == 0.001 && found.numbers.noSpeech == 0.2)
        #expect(found.numbers.meanLogProbability == -0.4 && found.numbers.compression == 1.3 && found.numbers.temperature == 0.6)
    }

    @Test func aMissingNumberStaysMissingAndIsNotZero() async throws {
        let some = try await transcript(of: Recognition("Yes.", numbers: RecognitionNumbers(loudest: 0.012, temperature: 0))).numbers
        #expect(some.loudest == 0.012 && some.temperature == 0)
        #expect(some.background == nil && some.noSpeech == nil && some.meanLogProbability == nil && some.compression == nil)
        let none = Transcript(text: "Yes.", isComplete: true).numbers
        #expect(none == Recognition("Yes.").numbers && none.loudest == nil && none.temperature == nil)
        #expect(none != RecognitionNumbers(loudest: 0, background: 0, noSpeech: 0, meanLogProbability: 0, compression: 0, temperature: 0))
    }
}
