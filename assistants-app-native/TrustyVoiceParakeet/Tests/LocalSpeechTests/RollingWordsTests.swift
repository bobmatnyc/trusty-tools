import Foundation
@testable import LocalSpeech
import Testing

/// Always the same numbers for one seed, so that a failure can be repeated.
struct SeededNumbers: RandomNumberGenerator {
    private var state: UInt64
    init(seed: Int) { state = UInt64(seed) &* 0x9E37_79B9_7F4A_7C15 &+ 1 }

    mutating func next() -> UInt64 {
        state = state &+ 0x9E37_79B9_7F4A_7C15
        var mixed = (state ^ (state >> 30)) &* 0xBF58_476D_1CE4_E5B9
        mixed = (mixed ^ (mixed >> 27)) &* 0x94D0_49BB_1331_11EB
        return mixed ^ (mixed >> 31)
    }
}

/// Words with pauses of any length, and now and then the same word twice.
struct RandomSpeech {
    /// Of Parakeet, in seconds.
    static let step = 0.08
    var words: [RollingWord] = []
    var end = 0.0

    /// `hasShortWords`: some last one step only, and the pauses are full steps, also none.
    init(count: Int, hasShortWords: Bool = false, using numbers: inout SeededNumbers) {
        for index in 0..<count {
            let pause = Int.random(in: 0..<12, using: &numbers) == 0 ? Double.random(in: 1...20, using: &numbers)
                : hasShortWords ? Double(Int.random(in: 0...4, using: &numbers)) * Self.step : Double.random(in: 0.05...0.4, using: &numbers)
            let start = end + pause
            let isShort = hasShortWords && Int.random(in: 0..<6, using: &numbers) == 0
            end = start + (isShort ? Self.step : Double.random(in: 0.15...0.9, using: &numbers))
            let isTwice = Int.random(in: 0..<15, using: &numbers) == 0
            words.append(RollingWord(text: isTwice ? words.last?.text ?? "w0" : "w\(index)", start: start, end: end))
        }
        end += Double.random(in: 0...3, using: &numbers)
    }

    /// What an engine hears between two places: the times are a little wrong, and a cut word is a wrong one.
    /// With `inSteps` each word moves by a whole step or not at all.
    func heard(from start: Double, to end: Double, inSteps: Bool = false, using numbers: inout SeededNumbers) -> [RollingWord] {
        var before = start
        return words.compactMap { word -> RollingWord? in
            let first = max(word.start, start), last = min(word.end, end)
            guard last - first > 0.02 else { return nil }
            guard first == word.start, last == word.end else { return RollingWord(text: "piece", start: first, end: last) }
            let shift = inSteps ? Double(Int.random(in: -1...1, using: &numbers)) * Self.step : Double.random(in: -0.04...0.04, using: &numbers)
            // In order, as `RollingEar` gives them.
            before = min(max(first + shift, before), end)
            return RollingWord(text: word.text, start: before, end: max(before, min(last + shift, end)))
        }
    }
}

struct RollingWordsTests {
    private static let rules = RollingRules(windowLimit: 15)

    private func word(_ text: String, _ start: Double, _ end: Double) -> RollingWord { RollingWord(text: text, start: start, end: end) }

    @Test(arguments: 0..<200) func randomWindowsGiveEachWordOnce(seed: Int) {
        var numbers = SeededNumbers(seed: seed)
        let speech = RandomSpeech(count: 120, using: &numbers)
        var words = RollingWords(Self.rules), fixed: [RollingWord] = [], now = 0.0, passes = 0
        while now < speech.end, passes < 5_000 {
            passes += 1
            // A slow engine gets much new sound, a fast one little.
            now = min(speech.end, now + Double.random(in: 0.2...9, using: &numbers))
            var end = min(now, words.start + 15)
            while true {
                // Now and then a longer window failed.
                let isShortened = end - words.start > 5 && Int.random(in: 0..<6, using: &numbers) == 0
                if isShortened { end = Double.random(in: words.start + 4.4...end - 0.1, using: &numbers) }
                let heard = speech.heard(from: words.start, to: end, using: &numbers)
                fixed += words.take(heard, upTo: end, isLast: end == speech.end, isShortened: isShortened)
                guard end < now, passes < 5_000 else { break }
                passes += 1
                end = min(now, words.start + 15)
            }
        }
        #expect(passes < 5_000, "each pass must get further")
        #expect(fixed.map(\.text) == speech.words.map(\.text))
        #expect(zip(fixed, fixed.dropFirst()).allSatisfy { $0.end <= $1.start })
        #expect(fixed.allSatisfy { $0.start <= $0.end })
    }

    /// The times of Parakeet go in steps, and a word can be as short as one step. Real repeats are there too. Very rarely
    /// two copies move so that nobody can tell them apart: about 1 word of 100,000. Before the neighbours counted it was
    /// 1 of 100, so most of these recordings were wrong.
    @Test func aStepNeitherDoublesNorLosesAWord() {
        let wrong = (0..<200).filter { !isRight(seed: $0) }
        #expect(wrong.count <= 2, "recordings with a lost or doubled word: \(wrong)")
    }

    private func isRight(seed: Int) -> Bool {
        var numbers = SeededNumbers(seed: seed)
        let speech = RandomSpeech(count: 120, hasShortWords: true, using: &numbers)
        var words = RollingWords(Self.rules), fixed: [RollingWord] = [], now = 0.0, end = 0.0, passes = 0
        while end < speech.end, passes < 5_000 {
            passes += 1
            if end == now { now = min(speech.end, now + Double.random(in: 0.2...9, using: &numbers)) }
            end = min(now, words.start + 15)
            let heard = speech.heard(from: words.start, to: end, inSteps: true, using: &numbers)
            fixed += words.take(heard, upTo: end, isLast: end == speech.end)
        }
        return fixed.map(\.text) == speech.words.map(\.text)
    }

    @Test func aShortWordThatMovesByItsLengthIsNotDoubled() {
        var words = RollingWords(Self.rules)
        for end in [4.0, 5] { _ = words.take([word("a", 1, 1.08)], upTo: end, isLast: false) }
        #expect(words.take([word("a", 1.08, 1.16)], upTo: 6, isLast: false).isEmpty)
        #expect(words.take([word("A,", 1.08, 1.16), word("b", 5, 5.5)], upTo: 9, isLast: true).map(\.text) == ["b"])
    }

    /// The second one was too near to the live edge for the first passes.
    @Test(arguments: [0, 0.08, -0.08]) func aRealRepeatStays(move: Double) {
        var words = RollingWords(Self.rules)
        let heard = [word("very", 1, 1.08), word("very", 1.16, 1.24), word("good", 1.4, 1.8)]
        #expect(words.take(heard, upTo: 3, isLast: false).isEmpty)
        #expect(words.take(heard, upTo: 3.1, isLast: false).map(\.text) == ["very"])
        let moved = heard.map { word($0.text, $0.start + move, $0.end + move) }
        #expect(words.take(moved, upTo: 6, isLast: true).map(\.text) == ["very", "good"])
    }

    @Test func aRepeatStaysWhenTheMarkIsNotHeardAgain() {
        var words = RollingWords(Self.rules)
        let heard = [word("no", 1, 1.2), word("no", 1.3, 1.5), word("way", 1.6, 1.9)]
        _ = words.take(heard, upTo: 3, isLast: false)
        #expect(words.take(heard, upTo: 3.3, isLast: false).map(\.text) == ["no"])
        #expect(words.take(Array(heard[1...]), upTo: 6, isLast: true).map(\.text) == ["no", "way"])
    }

    @Test func aWordWithoutTimesAfterAFixedWordStays() {
        var words = RollingWords(Self.rules)
        for end in [4.0, 5] { _ = words.take([word("a", 1, 1.3)], upTo: end, isLast: false) }
        // The mark is another word now, and the new one stands at the start of the window.
        let new = RollingWord(text: "b", start: 0.9, end: 0.9, isTimed: false)
        #expect(words.take([new, word("uh", 1, 1.2), word("c", 5, 5.5)], upTo: 9, isLast: true).map(\.text) == ["b", "c"])
    }

    @Test func aWordNeedsTwoPassesAndTwoSeconds() {
        var words = RollingWords(Self.rules)
        #expect(words.take([word("one", 0.5, 1)], upTo: 4, isLast: false).isEmpty)
        #expect(words.tail.map(\.text) == ["one"])
        let next = [word("One,", 0.5, 1), word("two", 3.5, 4)]
        #expect(words.take(next, upTo: 5, isLast: false).map(\.text) == ["One,"])
        // Two passes agree, but it is too near to the edge.
        #expect(words.take(next, upTo: 5.5, isLast: false).isEmpty)
        #expect(words.take(next, upTo: 6, isLast: false).map(\.text) == ["two"])
    }

    @Test func aChangedWordIsNotFixed() {
        var words = RollingWords(Self.rules)
        _ = words.take([word("ice", 0, 0.5), word("cream", 0.6, 1)], upTo: 4, isLast: false)
        #expect(words.take([word("I", 0, 0.2), word("scream", 0.3, 1)], upTo: 5, isLast: false).isEmpty)
        #expect(words.take([word("I", 0, 0.2), word("scream", 0.3, 1)], upTo: 6, isLast: false).map(\.text) == ["I", "scream"])
    }

    /// The word is there, but at another time: the text shows where the new words begin.
    @Test func movedTimesNeitherDoubleNorLoseAWord() {
        var words = RollingWords(Self.rules)
        for end in [5.0, 6] { _ = words.take([word("a", 1, 1.3), word("b", 1.3, 1.6)], upTo: end, isLast: false) }
        #expect(words.tail.isEmpty)
        #expect(words.take([word("b", 1.45, 1.95), word("c", 1.5, 1.6)], upTo: 7, isLast: true).map(\.text) == ["c"])
    }

    @Test func aFullWindowIsCutAtItsWidestPause() {
        var words = RollingWords(Self.rules)
        let heard = [word("a", 8, 9), word("b", 9.1, 10), word("c", 11, 12), word("d", 12.1, 15)]
        #expect(words.take(heard, upTo: 15, isLast: false).map(\.text) == ["a", "b"])
        #expect(words.start > 8.9 && words.start < 9.1)
    }

    /// A new window just before it would begin with the end of the word before.
    @Test func oneWordInAFullWindowIsFixedUnlessItIsAtTheEnd() {
        var words = RollingWords(Self.rules)
        #expect(words.take([word("alone", 1.1, 1.8)], upTo: 15, isLast: false).map(\.text) == ["alone"])
        words = RollingWords(Self.rules)
        #expect(words.take([word("cut", 14.2, 15)], upTo: 15, isLast: false).isEmpty)
        #expect(words.start > 14 && words.start < 14.2)
        #expect(words.tail.map(\.text) == ["cut"])
    }

    @Test func aFullWindowWithoutWordsMovesOn() {
        var words = RollingWords(Self.rules)
        #expect(words.take([], upTo: 15, isLast: false).isEmpty)
        #expect(words.start == 13)
    }

    @Test func theLastWordsAreFixedWithoutAnotherPass() {
        var words = RollingWords(Self.rules)
        _ = words.take([word("late", 3.5, 4)], upTo: 4, isLast: false)
        #expect(words.finish().map(\.text) == ["late"])
        #expect(words.finish().isEmpty)
    }
}
