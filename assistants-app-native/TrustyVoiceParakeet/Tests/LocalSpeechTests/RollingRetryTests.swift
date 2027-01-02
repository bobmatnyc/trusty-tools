import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

struct RollingRetryTests {
    private struct Fault: Error {}
    private static let rate = RollingRules.rate

    @Test func moreSoundComesFirstThenShorterWindowsThenTheError() throws {
        var retry = RollingRetry()
        var tried: [Int] = []
        for seconds in [5, 9, 15, 15, 15, 15] {
            let window = try retry.window(0..<seconds * Self.rate)
            #expect(window.isShortened == (tried.count > 2))
            tried.append(window.samples.count)
            try retry.note(Fault(), in: window.samples)
        }
        #expect(Set(tried).count == 6, "never the same sound twice")
        #expect(tried.max() == 15 * Self.rate)
        #expect(throws: Fault.self) { try retry.window(0..<15 * Self.rate) }
        // More sound can still help.
        #expect(try retry.window(0..<16 * Self.rate).samples.count == 16 * Self.rate)
    }

    @Test(arguments: [ModelProblem.missing, .damaged]) func withoutAGoodModelThereIsNoOtherTry(problem: ModelProblem) {
        var retry = RollingRetry()
        #expect(throws: problem) { try retry.note(problem, in: 0..<Self.rate) }
    }
}

@MainActor struct FailedPassTests {
    private let recording = TestRecording(RollingLoopTests.script, seconds: 24)
    private static let fault = TranscriptionError.failed(code: 7)

    @Test func aFailedPassKeepsTheTextAndWaitsForMoreSound() async {
        let engine = recording.engine
        recording.start()
        recording.speak(to: 4, inOnePiece: true)
        await eventually { recording.provisional != nil }
        let shown = recording.events
        engine.error = Self.fault
        recording.speak(to: 5, inOnePiece: true)
        await eventually { engine.passes.count == 2 }
        try? await Task.sleep(for: .milliseconds(200))
        #expect(engine.passes.count == 2, "not again without more sound")
        #expect(recording.events == shown)
        engine.error = nil
        recording.speak(to: 24)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.text == RollingLoopTests.all && recording.finals.count == 1)
    }

    /// Long windows always fail: nothing is left out, neither in the live text nor in the final one.
    @Test func shorterWindowsLoseNoWord() async {
        recording.engine.error = Self.fault
        recording.engine.fails = { $0.upperBound - $0.lowerBound > 7 }
        recording.start()
        recording.speak(to: 24, inOnePiece: true)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.text == RollingLoopTests.all)
        #expect(recording.finals.first?.map(\.text).joined(separator: " ") == RollingLoopTests.all)
    }

    /// The pass after Stop never works. The words that were shown are kept, and the missing rest is said.
    @Test func aFailureAfterStopConfirmsTheShownWordsAndSaysSo() async {
        recording.start()
        recording.speak(to: 5, inOnePiece: true)
        await eventually { recording.provisional != nil }
        let shown = recording.provisional
        #expect(recording.confirmed.isEmpty)
        recording.engine.error = Self.fault
        recording.speak(to: 12, inOnePiece: true)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.text == shown && recording.provisional == "")
        #expect(recording.events.last == .failed(.engine(code: 7)) && recording.finals.isEmpty)
        #expect(recording.engine.passes.count <= 6)
    }
}
