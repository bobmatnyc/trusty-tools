import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing
@testable import VoiceMacCore

/// Dictation and the live text of a meeting have one Parakeet.
@MainActor struct SharedModelTests {
    private let model = TemporaryModel()
    private let recognizer = FakeTimedRecognizer(FakeTimedRecognizer.words("one two three four five six seven eight nine ten"))

    private func makeTranscriber() async throws -> ModelTranscriber {
        try await model.store.download { _ in }
        // The sound of the dictation: the words from "three" to "four".
        let spoken = Array(FakeTimedRecognizer.sound(seconds: 4)[12_000..<24_800])
        return ModelTranscriber(store: model.store, recognizer: recognizer, log: FakeLog()) { _, take in take(spoken) }
    }

    private func makeLoop(_ transcriber: ModelTranscriber) -> RollingLoop {
        RollingLoop(sharing: transcriber.engine, engine: "Fake", model: "Fake 1", language: "en", windowLimit: 15)
    }

    /// A stream that stays open, with four seconds of sound.
    private func makeSound() -> (AsyncStream<[Float]>, AsyncStream<[Float]>.Continuation) {
        let (sound, microphone) = AsyncStream.makeStream(of: [Float].self)
        microphone.yield(FakeTimedRecognizer.sound(seconds: 4))
        return (sound, microphone)
    }

    @Test func aDictationBesideTwoLoopsGetsItsOwnTextFromTheOneModel() async throws {
        let transcriber = try await makeTranscriber(), first = makeLoop(transcriber), second = makeLoop(transcriber)
        try await transcriber.prepare()
        recognizer.hangs = true
        let (me, myEnd) = makeSound(), (others, othersEnd) = makeSound()
        let events = [first.start(me), second.start(others)]
        await eventually { recognizer.hanging == 1 }
        try await transcriber.begin(FakeSound(), broke: {})
        let dictation = Task { await transcriber.finish() }
        recognizer.letGo()
        #expect(await dictation.value == Transcript(text: "three four", isComplete: true))
        #expect(recognizer.loads == 1 && recognizer.mostAtOnce == 1)
        first.cancel()
        second.cancel()
        withExtendedLifetime((myEnd, othersEnd, events)) {}
    }

    /// Else the end of the meeting would unload the engine that the user has chosen meanwhile, and the next dictation fails.
    @Test func aModelThatAMeetingLoadedIsNotYetReadyForDictation() async throws {
        let transcriber = try await makeTranscriber(), loop = makeLoop(transcriber)
        let (sound, end) = makeSound()
        let events = loop.start(sound)
        await eventually { recognizer.passes.count == 1 }
        #expect(transcriber.engine.state == .ready)
        #expect(await transcriber.model() == .needsPreparing)
        try await transcriber.prepare()
        #expect(await transcriber.model() == .ready)
        loop.cancel()
        #expect(transcriber.engine.state == .ready)
        try await transcriber.begin(FakeSound(), broke: {})
        #expect(await transcriber.finish().text == "three four")
        #expect(recognizer.loads == 1)
        withExtendedLifetime((end, events)) {}
    }
}
