import Testing
import TrustyVoiceKit
@testable import ConversationTester

/// Gives these numbers, then ones: with a one no small sound comes.
struct FixedNumbers: RandomNumberGenerator, Sendable {
    var numbers: [UInt64] = []
    mutating func next() -> UInt64 { numbers.isEmpty ? 1 : numbers.removeFirst() }
}

/// SplitMix64: always the same numbers for a seed.
private struct Seeded: RandomNumberGenerator, Sendable {
    var state: UInt64
    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var mixed = state
        mixed = (mixed ^ (mixed >> 30)) &* 0xBF58_476D_1CE4_E5B9
        mixed = (mixed ^ (mixed >> 27)) &* 0x94D0_49BB_1331_11EB
        return mixed ^ (mixed >> 31)
    }
}

private struct FakeVoice: SpeechSource {
    let sampleRate = 10.0
    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        AsyncThrowingStream { output in
            if text == "nothing" { output.finish(); return }
            output.yield([0.5, 0.5])
            output.yield([0.5])
            output.finish()
        }
    }
}

struct ReadingPlanTests {
    private static let market = "I went to the market this morning, and I bought some fresh bread because the old one was gone."
    private static let first = "I went to the market this morning,", second = "and I bought some fresh bread", third = "because the old one was gone."

    private func plan(_ numbers: [UInt64], isEnglish: Bool = true) -> ReadingPlan {
        ReadingPlan(isEnglish: isEnglish, random: FixedNumbers(numbers: numbers))
    }

    private func piece(_ text: String, _ pause: Int = 0, isSound: Bool = false) -> SpokenPiece {
        SpokenPiece(text: text, pause: .milliseconds(pause), isSound: isSound)
    }

    @Test func anAnswerComesFirst() {
        var plan = plan([10, 50, 0, 1, 30])
        #expect(plan.pieces(of: Self.market, withSounds: true) == [
            piece("Right.", isSound: true), piece(Self.first, 230), piece(Self.second, 130), piece(Self.third, 170)
        ])
    }

    @Test func aHesitationComesBetweenTwoPieces() {
        var plan = plan([10, 50, 1, 0, 1, 0, 5])
        #expect(plan.pieces(of: Self.market, withSounds: true) == [
            piece(Self.first), piece(Self.second, 130), piece("Hmm.", 205, isSound: true), piece(Self.third, 170)
        ])
    }

    @Test func theSameSoundNeverComesTwiceInARow() {
        var plan = plan([0, 1, 0, 0, 1, 0])
        #expect(plan.pieces(of: "one two three", withSounds: true).first?.text == "Right.")
        #expect(plan.pieces(of: "one two three", withSounds: true).first?.text == "I see.")
    }

    @Test func theSoundIsNotTheUsersOwnFirstWord() {
        var plan = plan([0, 1, 0])
        #expect(plan.pieces(of: "Right, let us go", withSounds: true).first?.text == "I see.")
    }

    @Test func noSoundWithoutTheSwitchInAnotherLanguageOrForAShortWord() {
        let zeros = [UInt64](repeating: 0, count: 20)
        var english = plan(zeros), other = plan(zeros, isEnglish: false)
        #expect(!english.pieces(of: Self.market, withSounds: false).contains { $0.isSound })
        #expect(!other.pieces(of: Self.market, withSounds: true).contains { $0.isSound })
        #expect(english.pieces(of: "stop it", withSounds: true) == [piece("stop it")])
    }

    @Test func sentencesGetALongerPauseAndShortOnesStayWhole() {
        var plan = plan([0, 0])
        #expect(plan.pieces(of: "Hello, my friend. How are you?", withSounds: false) == [piece("Hello, my friend."), piece("How are you?", 350)])
    }

    /// 300 readings with fixed numbers: every word once and in order, the sounds rare and varied.
    @Test func allWordsStayAndTheSoundsAreSparse() {
        let texts = [Self.market, "yes", "well I think we should go there or maybe we stay at home while it rains and drink some tea",
                     "Call 555 1234 at 3.15; ask for Dr. Miller: he knows the way, the time and the price of it all.\nThank you!"]
        var plan = ReadingPlan(isEnglish: true, random: Seeded(state: 7)), sounds: [String] = [], pauses: Set<Duration> = []
        for round in 0..<300 {
            let text = texts[round % texts.count], pieces = plan.pieces(of: text, withSounds: true)
            let said = pieces.filter { !$0.isSound }.map(\.text).joined(separator: " ")
            #expect(said.split(whereSeparator: \.isWhitespace) == text.split(whereSeparator: \.isWhitespace))
            let own = pieces.filter(\.isSound)
            #expect(own.count <= 1 && own.allSatisfy { ReadingPlan.isSound($0.text) } && pieces.first?.pause == .zero)
            sounds += own.map(\.text)
            pauses.formUnion(pieces.dropFirst().map(\.pause))
        }
        #expect((30...150).contains(sounds.count), "at times, not each time")
        #expect(!zip(sounds, sounds.dropFirst()).contains { $0 == $1 })
        #expect(Set(sounds).count > 4 && pauses.count > 20)
        #expect(pauses.allSatisfy { $0 >= .milliseconds(120) && $0 <= .milliseconds(750) })
    }

    @Test func eachPartGetsItsOwnPause() async throws {
        let voice = PacedVoice(FakeVoice())
        voice.expect([piece("one"), piece("...", 300), piece("two", 400), piece("nothing", 400), piece("two", 200)])
        func sound(_ text: String) async throws -> [Float] {
            var all: [Float] = []
            for try await samples in voice.audio(for: text) { all += samples }
            return all
        }
        #expect(try await sound("one") == [0.5, 0.5, 0.5])
        #expect(try await sound("two") == [0, 0, 0, 0, 0.5, 0.5, 0.5], "the kit skips a part without letters")
        #expect(try await sound("nothing").isEmpty, "silence alone would hide that the voice failed")
        #expect(try await sound("two") == [0, 0, 0.5, 0.5, 0.5])
    }
}
