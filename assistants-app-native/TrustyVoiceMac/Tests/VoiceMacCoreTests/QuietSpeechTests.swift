import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing
@testable import VoiceMacCore

/// The app as it would be with the rule switched off.
private struct WithoutQuietRule: Recognizer {
    let minimumSamples = 0
    let base: FakePartRecognizer
    func load(from folder: URL) async throws {}
    func unload() async {}
    func text(of samples: [Float]) async throws -> String { try await recognition(of: samples).text }
    func recognition(of samples: [Float]) async throws -> Recognition {
        try await base.recognition(of: samples, quietRuleIsOn: false)
    }
}

private let sure = WindowNumbers(noSpeech: 0.05, meanLogProbability: -0.2, compression: 1.2, temperature: 0)
private func window(noSpeech: Float? = 0.05, mean: Float? = -0.2, compression: Float? = 1.2, temperature: Float? = 0) -> WindowNumbers {
    WindowNumbers(noSpeech: noSpeech, meanLogProbability: mean, compression: compression, temperature: temperature)
}

/// Two seconds whose tenths change between background and words.
private let words: [Float] = (0..<10).flatMap { _ in sound(0.1, 0.001) + sound(0.1, 0.012) }
private let click = sound(1, 0.001) + sound(0.1, 0.015) + sound(0.9, 0.001)

/// One row of the table in the scope: one part for each window, two seconds each.
struct QuietCase: Sendable {
    let samples: [Float], windows: [WindowNumbers], verdict: QuietVerdict
    init(_ samples: [Float], _ windows: [WindowNumbers], _ verdict: QuietVerdict) {
        self.samples = samples
        self.windows = windows
        self.verdict = verdict
    }
}

private let cases: [QuietCase] = [
    QuietCase(sound(2, 0.015), [sure], .nearBackground), QuietCase(words, [sure], .insert),
    QuietCase(words, [window(mean: -0.6)], .unsure), QuietCase(words, [window(noSpeech: 0.4)], .unsure),
    QuietCase(words, [window(compression: 2.5)], .unsure), QuietCase(words, [window(temperature: 0.2)], .unsure),
    QuietCase(words, [window(mean: nil)], .numberMissing), QuietCase(words, [window(noSpeech: .nan)], .numberMissing),
    QuietCase(click, [sure], .nearBackground), QuietCase(words + words, [sure, window(mean: -0.6)], .unsure),
    QuietCase(words + words, [sure, window(noSpeech: nil)], .numberMissing)
]

@MainActor struct QuietSpeechTests {
    /// Kept for the whole test: its end deletes the files.
    let model = TemporaryModel()
    let recognizer = FakePartRecognizer()

    /// With the rule on, this is the recognizer as the app uses it, without a word about the rule.
    private func dictate(_ samples: [Float], _ parts: [SpokenPart], ruleIsOn: Bool = true, prepare: @MainActor (Rig) -> Void = { _ in },
                         atStop: @MainActor (Rig) -> Void = { _ in }) async throws -> Rig {
        let store = FakeStore()
        try await model.store.download { _ in }
        store.engine = .whisper
        recognizer.found = parts
        let used: any Recognizer = ruleIsOn ? recognizer : WithoutQuietRule(base: recognizer)
        let engine = ModelTranscriber(store: model.store, recognizer: used, log: FakeLog()) { _, take in
            _ = take(samples)
            return true
        }
        let rig = Rig(store: store, third: engine)
        await rig.app.settle()
        prepare(rig)
        await rig.record()
        atStop(rig)
        await rig.optionW()
        return rig
    }

    private func numbers(_ rig: Rig) -> [LoggedNumbers] {
        rig.log.events.compactMap { event -> LoggedNumbers? in
            guard case .recognized(let logged) = event else { return nil }
            return logged
        }
    }

    // MARK: The rule

    @Test func theRuleIsSwitchedOn() { #expect(QuietSpeech.isSwitchedOn) }

    @Test func anAcceptedQuietTextGoesInWithoutANotice() async throws {
        let rig = try await dictate(words, [SpokenPart(" Yes.", from: 0, to: 1.9, window: sure)])
        #expect(rig.app.phase == .idle && rig.app.heldWords == nil && !rig.app.needsHeldNotice)
        #expect(rig.mac.fields[1]?.text == "Yes." && rig.mac.presses == 1)
        #expect(rig.app.history.entries.map(\.text) == ["Yes."] && rig.app.history.entries.allSatisfy { $0.kept == nil })
        #expect(rig.log.events.contains(.inserted) && !rig.log.events.contains(.held(.tooQuiet)))
    }

    /// Too near the background, not sure, or a number that is missing: held with its whole text, which is also in the list.
    @Test(arguments: cases.filter { $0.verdict != .insert }) func aRefusedQuietTextIsStillHeld(_ row: QuietCase) async throws {
        let parts = row.windows.enumerated().map { index, window in
            SpokenPart(" Yes.", from: Double(index) * 2, to: Double(index) * 2 + 1.9, window: window)
        }
        let rig = try await dictate(row.samples, parts), text = parts.map { _ in "Yes." }.joined(separator: " ")
        #expect(rig.app.phase == .held(text, .tooQuiet))
        #expect(rig.mac.fields[1]?.text == "" && rig.mac.presses == 0)
        #expect(rig.app.history.entries.map(\.text) == [text])
        #expect(numbers(rig).map(\.isInserted) == [false] && numbers(rig).map(\.quietRule) == [row.verdict])
    }

    /// The rows of the table in the scope, with the switch in both positions.
    @Test(arguments: cases) func aQuietTextGoesInOnlyWithTheRuleAndAllItsSigns(_ row: QuietCase) async throws {
        let samples = row.samples, verdict = row.verdict
        recognizer.found = row.windows.enumerated().map { index, window in
            SpokenPart(" Yes.", from: Double(index) * 2, to: Double(index) * 2 + 1.9, window: window)
        }
        let before = try await recognizer.recognition(of: samples, quietRuleIsOn: false)
        #expect(before.isUncertain && before.doubts == [.quietRecording] && before.numbers.quietVerdict == verdict)
        let later = try await recognizer.recognition(of: samples, quietRuleIsOn: true)
        // What the app does.
        #expect(try await recognizer.recognition(of: samples) == later)
        #expect(later.isUncertain == (verdict != .insert) && later.doubts == (verdict == .insert ? [] : [.quietRecording]))
        #expect(later.text == before.text && later.numbers == before.numbers)
    }

    @Test(arguments: [false, true]) func silenceNeverReachesWhisper(ruleIsOn: Bool) async throws {
        recognizer.found = [SpokenPart(" Thank you.", from: 0, to: 2, window: sure)]
        let found = try await recognizer.recognition(of: sound(2, 0.003), quietRuleIsOn: ruleIsOn)
        #expect(found.text.isEmpty && recognizer.asked == 0)
        #expect(found.numbers == RecognitionNumbers(loudest: 0.003, background: 0.003))
    }

    /// Above the limit for speech the rule changes nothing, in either position.
    @Test func aLoudRecordingIsNotJudged() async throws {
        recognizer.found = [SpokenPart(" Yes.", from: 0, to: 2, window: window(temperature: 1))]
        let off = try await recognizer.recognition(of: sound(2, 0.1), quietRuleIsOn: false)
        #expect(!off.isUncertain && off.numbers.quietVerdict == nil)
        #expect(try await recognizer.recognition(of: sound(2, 0.1), quietRuleIsOn: true) == off)
    }

    /// One part without its own sound holds the whole text.
    @Test func eachPartMustBeAboveTheBackground() async throws {
        let samples = words + sound(2, 0.0035)
        recognizer.found = [SpokenPart(" Yes.", from: 0, to: 1.9, window: sure), SpokenPart(" Thank you.", from: 2.1, to: 3.9, window: sure)]
        let found = try await recognizer.recognition(of: samples, quietRuleIsOn: true)
        #expect(found.isUncertain && found.numbers.quietVerdict == .nearBackground)
    }

    @Test func eachLimitIsPartOfTheAllowedSide() {
        func verdict(rise: Float = 4, noSpeech: Float = 0.3, mean: Float = -0.5, compression: Float = 2.4, temperature: Float = 0,
                     loudest: Float = 0.012, background: Float = 0.001, doubts: Set<Doubt> = [.quietRecording]) -> QuietVerdict? {
            QuietSpeech.verdict(on: RecognitionNumbers(loudest: loudest, background: background, noSpeech: noSpeech, meanLogProbability: mean,
                                                       compression: compression, temperature: temperature, rise: rise), doubts: doubts)
        }
        #expect(verdict() == .insert)
        #expect(verdict(rise: Float(4).nextDown) == .nearBackground)
        #expect(verdict(noSpeech: Float(0.3).nextUp) == .unsure && verdict(mean: Float(-0.5).nextDown) == .unsure)
        #expect(verdict(compression: Float(2.4).nextUp) == .unsure && verdict(temperature: 0.2) == .unsure)
        // Impossible values, also straight from an engine.
        #expect(verdict(noSpeech: 1.1) == .numberMissing && verdict(noSpeech: -0.1) == .numberMissing)
        #expect(verdict(mean: 0.1) == .numberMissing && verdict(mean: .nan) == .numberMissing && verdict(rise: .infinity) == .numberMissing)
        #expect(verdict(compression: 0) == .numberMissing && verdict(compression: .infinity) == .numberMissing)
        #expect(verdict(temperature: -1) == .numberMissing && verdict(loudest: 0) == .numberMissing && verdict(background: 0) == .numberMissing)
        for doubt in Doubt.allCases where doubt != .quietRecording {
            #expect(verdict(doubts: [.quietRecording, doubt]) == .otherDoubt && verdict(doubts: [doubt]) == nil)
        }
        #expect(verdict(doubts: []) == nil)
    }

    // MARK: The numbers

    /// The worst window of the words that stay. A part that is dropped does not count.
    @Test func theNumbersAreThoseOfTheWorstWindow() async throws {
        recognizer.found = [SpokenPart(" One.", from: 0, to: 1.9, window: window(noSpeech: 0.2, mean: -0.1, compression: 1.5, temperature: 0)),
                            SpokenPart(" two.", from: 2, to: 3.9, window: window(noSpeech: 0.1, mean: -0.4, compression: 1.1, temperature: 0.4)),
                            SpokenPart(" [Music]", from: 2, to: 3.9, window: window(noSpeech: 0.9, mean: -3, compression: 9, temperature: 1))]
        let found = try await recognizer.recognition(of: words + words).numbers
        #expect(found.noSpeech == 0.2 && found.meanLogProbability == -0.4 && found.compression == 1.5 && found.temperature == 0.4)
        #expect(found.loudest == 0.012 && found.background == 0.001)
        // Without words the numbers of all windows are there, for the measurement.
        recognizer.found = [SpokenPart(" [Music]", from: 0, to: 2, window: window(noSpeech: 0.9))]
        let none = try await recognizer.recognition(of: words)
        #expect(none.text.isEmpty && none.numbers.noSpeech == 0.9 && none.numbers.quietVerdict == nil)
    }

    @Test func aNumberThatIsMissingInOneWindowIsMissing() async throws {
        recognizer.found = [SpokenPart(" One.", from: 0, to: 1.9, window: sure),
                            SpokenPart(" two.", from: 2, to: 3.9, window: window(noSpeech: .nan, mean: -.infinity, compression: .infinity, temperature: nil))]
        let found = try await recognizer.recognition(of: words + words).numbers
        #expect(found.noSpeech == nil && found.meanLogProbability == nil && found.compression == nil && found.temperature == nil)
        #expect(found.loudest != nil && found.background != nil)
        let broken = try await recognizer.recognition(of: words + [.nan] + words).numbers
        #expect(broken.loudest == nil && broken.background == nil && broken.rise == nil)
    }

    /// Two of 20 tenths are quieter, so the third one is the background. It is never below its floor.
    @Test func theBackgroundIsTheLevelThatATenthStaysBelow() {
        #expect(Loudness(sound(0.2, 0.001) + sound(0.3, 0.002) + sound(1.5, 0.01)).background == 0.002)
        #expect(Loudness(sound(1, 0) + sound(1, 0.01)).background == 0.0005)
        #expect(Loudness([]).background == nil)
    }

    // MARK: The app and its log

    @Test(arguments: [false, true]) func theLogGetsOneEventWithRoundedNumbersAndNoWord(ruleIsOn: Bool) async throws {
        let part = SpokenPart(" secret", from: 0, to: 1.9, window: window(noSpeech: 0.123, mean: -0.2345, compression: 1.234))
        let rig = try await dictate(words, [part], ruleIsOn: ruleIsOn)
        #expect(rig.app.phase == (ruleIsOn ? .idle : .held("secret", .tooQuiet)))
        #expect(rig.mac.fields[1]?.text == (ruleIsOn ? "secret" : "") && rig.mac.presses == (ruleIsOn ? 1 : 0))
        let logged = try #require(numbers(rig).first)
        #expect(numbers(rig).count == 1 && rig.log.events.last == .recognized(logged))
        #expect(logged.loudestDecibels == -38 && logged.backgroundDecibels == -60 && logged.noSpeechPercent == 12)
        #expect(logged.meanLogProbability == -0.23 && logged.compression == 1.23 && logged.temperature == 0)
        #expect(logged.isInserted == ruleIsOn && logged.quietRule == .insert)
        #expect(!String(describing: rig.log.events).contains("secret"))
    }

    @Test func aLoudDictationIsLoggedWithoutAVerdict() async throws {
        let rig = try await dictate(sound(2, 0.1), [SpokenPart(" Yes.", from: 0, to: 2)], ruleIsOn: false)
        #expect(rig.app.phase == .idle)
        #expect(numbers(rig) == [LoggedNumbers(RecognitionNumbers(loudest: 0.1, background: 0.1), isInserted: true)])
    }

    /// The rule goes before none of the password rules.
    @Test(arguments: [false, true]) func nearAPasswordFieldNothingIsLoggedOrInserted(ruleIsOn: Bool) async throws {
        let part = SpokenPart(" secret", from: 0, to: 1.9, window: sure)
        let atStart = try await dictate(words, [part], ruleIsOn: ruleIsOn, prepare: { $0.mac.fields[1]?.isSecure = true })
        let atStop = try await dictate(words, [part], ruleIsOn: ruleIsOn, atStop: { $0.mac.fields[1]?.isSecure = true })
        let atInsertion = try await dictate(words, [part], ruleIsOn: ruleIsOn, atStop: { rig in
            rig.mac.whenRead = { [mac = rig.mac] in mac.fields[1]?.isSecure = true }
        })
        for rig in [atStart, atStop] {
            #expect(rig.mac.fields[1]?.text == "" && rig.mac.presses == 0 && rig.app.history.entries.isEmpty)
            #expect(numbers(rig).isEmpty)
        }
        #expect(atInsertion.mac.presses == 0 && numbers(atInsertion).isEmpty == ruleIsOn)
    }

    @Test(arguments: [false, true]) func withAnUnknownAnswerAboutAPasswordFieldNothingIsLogged(ruleIsOn: Bool) async throws {
        let rig = try await dictate(words, [SpokenPart(" secret", from: 0, to: 1.9, window: sure)], ruleIsOn: ruleIsOn,
                                    atStop: { $0.mac.checkFails = true })
        #expect(rig.log.events.contains(.passwordUnknown) && numbers(rig).isEmpty && rig.app.history.entries.isEmpty)
    }

    @Test func onlyWhisperLogsNumbers() async {
        let rig = Rig()
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .idle && rig.log.events == [.started, .stopped, .inserted])
    }

    @Test func aLoggedNumberIsMissingWhenItCannotBeAWholeNumber() {
        let none = LoggedNumbers(RecognitionNumbers(), isInserted: false)
        let odd = LoggedNumbers(RecognitionNumbers(loudest: 0, background: .nan, noSpeech: .infinity, meanLogProbability: -.infinity,
                                                   compression: .greatestFiniteMagnitude, temperature: .nan), isInserted: false)
        #expect(none == odd && none.loudestDecibels == nil && none.temperature == nil)
    }
}
