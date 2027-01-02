import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing
@testable import VoiceMacCore

/// Whisper in small: gives the same parts for each sound, also for silence.
@MainActor final class FakePartRecognizer: PartRecognizer {
    nonisolated let minimumSamples = 0
    var found: [SpokenPart] = []
    private(set) var asked = 0
    /// Of the last sound.
    private(set) var edges: [Int] = []
    func load(from folder: URL) async throws {}
    func unload() async {}
    func parts(of samples: [Float], edges: [Int]) async throws -> [SpokenPart] {
        asked += 1
        self.edges = edges
        return found
    }
}

/// Seconds of a tone with this loudness.
func sound(_ seconds: Double, _ level: Float) -> [Float] {
    (0..<Int(seconds * 16_000)).map { $0 % 2 == 0 ? level : -level }
}

@MainActor struct SpokenPartTests {
    /// Kept for the whole test: its end deletes the files.
    let model = TemporaryModel()
    let recognizer = FakePartRecognizer()

    /// One dictation with Whisper, from the first key press to its end.
    private func dictate(_ samples: [Float], _ parts: SpokenPart..., inSecureField isSecure: Bool = false) async throws -> Rig {
        let store = FakeStore()
        try await model.store.download { _ in }
        store.engine = .whisper
        recognizer.found = parts
        let engine = ModelTranscriber(store: model.store, recognizer: recognizer, log: FakeLog()) { _, take in
            _ = take(samples)
            return true
        }
        let rig = Rig(store: store, third: engine)
        await rig.app.settle()
        await rig.record()
        rig.mac.fields[1]?.isSecure = isSecure
        await rig.optionW()
        return rig
    }

    /// The text that waits in the pane because the app is not sure of it. Nothing was inserted then.
    private func uncertainText(_ rig: Rig) -> String? {
        guard case .held(let text, let reason) = rig.app.phase, reason.line.contains("very quiet"),
              reason.line.contains("Check the text"), reason.line.contains("copy"),
              rig.mac.presses == 0, rig.mac.fields[1]?.text == "" else { return nil }
        return text
    }

    @Test(arguments: [Float(0), 0.003]) func silenceNeverReachesTheModel(level: Float) async throws {
        let rig = try await dictate(sound(2, level), SpokenPart(" Thank you for watching.", from: 0, to: 2))
        #expect(rig.app.phase == .notice(.nothingHeard))
        #expect(rig.mac.presses == 0)
        #expect(rig.app.history.entries.isEmpty)
        #expect(recognizer.asked == 0)
    }

    @Test(arguments: [Float(0.0035), 0.015, 0.019]) func aQuietDictationIsHeldAndNotLost(level: Float) async throws {
        let rig = try await dictate(sound(2, level), SpokenPart(" Call me on Friday.", from: 0, to: 2))
        #expect(uncertainText(rig) == "Call me on Friday.")
        #expect(rig.app.history.entries.map(\.text) == ["Call me on Friday."])
    }

    @Test func aQuietSentenceAfterALoudOneHoldsBoth() async throws {
        let rig = try await dictate(sound(2, 0.3) + sound(2, 0.015), SpokenPart(" Come any day,", from: 0, to: 1.9),
                                    SpokenPart(" but not on Friday.", from: 2.1, to: 4))
        #expect(uncertainText(rig) == "Come any day, but not on Friday.")
    }

    @Test func aPartInRoundBracketsIsHeld() async throws {
        let rig = try await dictate(sound(4, 0.1), SpokenPart(" Call Ann", from: 0, to: 2),
                                    SpokenPart(" (the older one).", from: 2, to: 4))
        #expect(uncertainText(rig) == "Call Ann (the older one).")
    }

    @Test func anUncertainTextOfAPasswordFieldIsNotListed() async throws {
        let rig = try await dictate(sound(2, 0.015), SpokenPart(" secret", from: 0, to: 2), inSecureField: true)
        #expect(uncertainText(rig) == "secret")
        #expect(rig.app.history.entries.isEmpty)
    }

    @Test func aLongTextWithoutAPauseIsHeldAndSaysWhy() async throws {
        let rig = try await dictate(sound(31, 0.1), SpokenPart(" Come any day.", from: 0, to: 31))
        #expect(rig.app.phase == .held("Come any day.", .noPause))
        #expect(Reason.noPause.line.contains("words may be missing"))
        #expect(rig.mac.presses == 0)
        #expect(rig.app.history.entries.map(\.text) == ["Come any day."])
    }

    /// Both sentences are loud enough, so they go in without a question.
    @Test func aSentenceInventedInAPauseIsDropped() async throws {
        let samples = sound(2, 0.1) + sound(4, 0.003) + sound(2, 0.012)
        let rig = try await dictate(samples, SpokenPart(" First.", from: 0, to: 1.9), SpokenPart(" Thank you.", from: 2.5, to: 5.5),
                                    SpokenPart(" Last.", from: 5.8, to: 8))
        #expect(rig.app.phase == .idle)
        #expect(rig.mac.fields[1]?.text == "First. Last.")
    }

    /// WhisperKit gives the last sentence of a window no end time, and its start is in the pause before it.
    @Test func aLastSentenceWithoutAnEndTimeIsHeldAndNotLost() async throws {
        let samples = sound(2, 0.1) + sound(1, 0) + sound(2, 0.1)
        let rig = try await dictate(samples, SpokenPart(" Come any day,", from: 0, to: 1.9),
                                    SpokenPart(" but not on Friday.", from: 2.3, to: 2.3))
        #expect(uncertainText(rig) == "Come any day, but not on Friday.")
    }

    @Test func aPartPlacedOnlyInThePauseBeforeItIsHeld() async throws {
        let rig = try await dictate(sound(1, 0) + sound(2, 0.1), SpokenPart(" Call me.", from: 0, to: 0.9))
        #expect(uncertainText(rig) == "Call me.")
    }

    @Test func aSentenceInventedInTheSilenceAtTheEndIsDropped() async throws {
        let rig = try await dictate(sound(2, 0.1) + sound(2, 0.003), SpokenPart(" First.", from: 0, to: 1.9),
                                    SpokenPart(" Thank you.", from: 2.5, to: 2.5))
        #expect(rig.app.phase == .idle)
        #expect(rig.mac.fields[1]?.text == "First.")
    }

    @Test(arguments: ["[Music]", " [BLANK_AUDIO]", "*sighs*", "...", "(...)", "<|nospeech|>", "\u{266A}"])
    func marksAndNoiseDescriptionsAreNoWords(noise: String) async throws {
        let rig = try await dictate(sound(2, 0.1), SpokenPart(noise, from: 0, to: 2))
        #expect(rig.app.phase == .notice(.nothingHeard))
    }

    @Test(arguments: [("[Music] Hello", "Hello"), ("[Music] [Applause] Hello.", "Hello."),
                      ("<|en|><|0.00|> Call Ann (the older one).<|1.50|>", "Call Ann (the older one)."),
                      (" Call [Ann] at 5.", "Call [Ann] at 5.")])
    func wordsNextToMarksAreInserted(found: String, text: String) async throws {
        let rig = try await dictate(sound(2, 0.1), SpokenPart(found, from: 0, to: 2))
        #expect(rig.app.phase == .idle)
        #expect(rig.mac.fields[1]?.text == text)
    }

    /// A long stretch without a pause does not hide that a part is quiet.
    @Test func eachRuleThatMakesATextUncertainHasItsName() async throws {
        let withPause = sound(2, 0.1) + sound(1, 0) + sound(2, 0.1)
        let cases: [(samples: [Float], part: SpokenPart, doubts: Set<Doubt>)] = [
            (sound(2, 0.1), SpokenPart(" Yes.", from: 0, to: 2), []),
            (sound(2, 0.015), SpokenPart(" Yes.", from: 0, to: 2), [.quietRecording]),
            (sound(2, 0.3) + sound(2, 0.015), SpokenPart(" Yes.", from: 2.1, to: 4), [.quietPart]),
            (withPause, SpokenPart(" Yes.", from: 2.3, to: 2.3), [.quietPartWithoutEnd]),
            (withPause, SpokenPart(" Yes.", from: .nan, to: 1), [.partWithoutPlace]),
            (sound(2, 0.1), SpokenPart(" (Yes.)", from: 0, to: 2), [.roundBrackets]),
            (sound(31, 0.1), SpokenPart(" Yes.", from: 0, to: 31), [.noPause]),
            (sound(20, 0.3) + sound(11, 0.015), SpokenPart(" Yes.", from: 21, to: 31), [.noPause, .quietPart])
        ]
        for (samples, part, doubts) in cases {
            recognizer.found = [part]
            let found = try await recognizer.recognition(of: samples)
            #expect(found.doubts == doubts)
            #expect(found.isUncertain == !doubts.isEmpty)
            #expect(found.mayMissWords == doubts.contains(.noPause))
        }
    }

    /// The way from the recognizer to the log, and what the app holds stays the same.
    @Test func theLogNamesEachReasonOfAnUncertainText() async throws {
        let rig = try await dictate(sound(20, 0.3) + sound(11, 0.015), SpokenPart(" secret", from: 21, to: 31))
        #expect(rig.app.phase == .held("secret", .noPause))
        #expect(rig.mac.presses == 0)
        let numbers = LoggedNumbers(RecognitionNumbers(loudest: 0.3, background: 0.015), isInserted: false)
        #expect(rig.log.events == [.started, .stopped, .held(.noPause), .doubt(.noPause), .doubt(.quietPart), .recognized(numbers)])
        #expect(!String(describing: rig.log.events).contains("secret"))
    }

    /// Whisper may give a part that ends after the sound, or no parts at all.
    @Test func partsOutsideTheSoundAreSafe() async throws {
        #expect(try await recognizer.text(of: []) == "")
        #expect(try await recognizer.text(of: sound(1, 0.1)) == "")
        recognizer.found = [SpokenPart(" Yes.", from: 0.5, to: 30), SpokenPart(" No.", from: 40, to: 30)]
        #expect(try await recognizer.text(of: sound(1, 0.1)) == "Yes. No.")
        // Times that make no sense, in a pause: no crash, and no word is lost.
        let samples = sound(1, 0.1) + sound(2, 0)
        for (start, end) in [(Double.nan, 2.0), (2, .nan), (.infinity, .infinity), (-.infinity, 2), (2, .infinity),
                             (2, 1.5), (1e300, 1e300)] {
            recognizer.found = [SpokenPart(" Yes.", from: start, to: end)]
            let found = try await recognizer.recognition(of: samples)
            #expect(found.text == "Yes." && found.isUncertain && !found.mayMissWords && found.doubts == [.partWithoutPlace])
            #expect(found.numbers.rise == nil && found.numbers.quietVerdict == nil)
            recognizer.found = [SpokenPart(" No.", from: 1.5, to: 1.5), SpokenPart(" Yes.", from: start, to: end)]
            #expect(try await recognizer.text(of: samples).hasSuffix("Yes."))
        }
        // Two parts that start in the same tenth.
        recognizer.found = [SpokenPart(" No.", from: 2, to: 2), SpokenPart(" Yes.", from: 2, to: 2)]
        #expect(try await recognizer.text(of: sound(2.2, 0) + sound(1, 0.1)) == "No. Yes.")
        // A mark after the start of a sentence does not cut off its sound.
        recognizer.found = [SpokenPart(" Yes.", from: 1, to: 1), SpokenPart("[Music]", from: 1.5, to: 3)]
        #expect(try await recognizer.text(of: sound(2, 0) + sound(1, 0.1)) == "Yes.")
    }
}
