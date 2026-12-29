import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

struct FinalGroupTests {
    /// Words of 0.4 s, one every half second, from `start`.
    private func words(_ text: String, from start: Double = 0) -> [RollingWord] {
        text.split(separator: " ").enumerated().map { index, word in
            RollingWord(text: String(word), start: start + Double(index) / 2, end: start + Double(index) / 2 + 0.4)
        }
    }

    /// Each text is a segment; they lie two seconds apart.
    private func live(_ texts: String...) -> [LiveSegment] {
        texts.enumerated().map { index, text in
            let words = self.words(text, from: Double(index) * 2)
            let segment = Segment(id: index + 1, start: words[0].start, end: words[words.count - 1].end, text: text)
            return LiveSegment(segment: segment, first: words[0], last: words[words.count - 1])
        }
    }

    @Test func aSafeBorderGivesAGroupForEachSegment() {
        let final = words("One tew three.") + words("Four five", from: 2.1)
        let groups = FinalGroup.groups(of: live("one two three", "four five"), final: final)
        #expect(groups == [FinalGroup(liveIDs: [1], start: 0, end: 1.4, text: "One tew three."),
                           FinalGroup(liveIDs: [2], start: 2, end: 2.9, text: "Four five")])
    }

    /// The last word of the first segment is changed, lost, moved, or has a new neighbour.
    @Test(arguments: ["one two tree", "one two", "one two three extra"]) func anUnsafeBorderJoinsItsSegments(first: String) {
        let final = words(first) + words("four five", from: 2) + words("six", from: 4)
        let groups = FinalGroup.groups(of: live("one two three", "four five", "six"), final: final)
        #expect(groups.map(\.liveIDs) == [[1, 2], [3]])
        #expect(groups.map(\.text) == [first + " four five", "six"])
        #expect(groups.map(\.end) == [2.9, 4.4])
    }

    @Test func aWordAtAnotherTimeIsAnotherWord() {
        let final = words("one two three", from: 0.8) + words("four five", from: 2.8)
        #expect(FinalGroup.groups(of: live("one two three", "four five"), final: final).map(\.liveIDs) == [[1, 2]])
    }

    /// "no" and "no" stand side by side twice, so nobody knows which place is the border.
    @Test func aBorderAtTwoPlacesIsNotSafe() {
        let no = [0.0, 0.2, 0.4].map { RollingWord(text: "no", start: $0, end: $0 + 0.2) }
        let live = no[..<2].enumerated().map { index, word in
            LiveSegment(segment: Segment(id: index + 1, start: word.start, end: word.end, text: "no"), first: word, last: word)
        }
        #expect(FinalGroup.groups(of: live, final: no) == [FinalGroup(liveIDs: [1, 2], start: 0, end: 0.4, text: "no no no")])
    }

    @Test func nothingHeardIsNoReplacement() {
        #expect(FinalGroup.groups(of: live("one", "two"), final: []) == [FinalGroup(liveIDs: [1, 2], start: 0, end: 2.4, text: "")])
        #expect(FinalGroup.groups(of: [], final: []).isEmpty)
    }

    /// Lost, new and changed words everywhere: each id and each final word is in one group.
    @Test(arguments: 0..<200) func randomChangesLoseNothing(seed: Int) {
        var numbers = SeededNumbers(seed: seed)
        let speech = RandomSpeech(count: 150, using: &numbers)
        var segments = RollingSegments(RollingRules(windowLimit: 15))
        let live = segments.add(speech.words, next: nil)
        var final: [RollingWord] = []
        for var word in speech.words {
            switch Int.random(in: 0..<12, using: &numbers) {
            case 0: continue
            case 1: word.text = "other"
            case 2: final.append(RollingWord(text: "new", start: word.start, end: word.start))
            default: break
            }
            final.append(word)
        }
        let groups = FinalGroup.groups(of: live, final: final)
        #expect(groups.flatMap(\.liveIDs) == live.map(\.segment.id))
        #expect(groups.map(\.text).joined(separator: " ") == final.text)
        #expect(groups.allSatisfy { !$0.liveIDs.isEmpty && !$0.text.isEmpty })
        #expect(zip(groups, groups.dropFirst()).allSatisfy { $0.end <= $1.start })
    }

    @Test func theSameWordsGiveOneGroupForEachSegment() {
        var numbers = SeededNumbers(seed: 7)
        let speech = RandomSpeech(count: 400, using: &numbers)
        var segments = RollingSegments(RollingRules(windowLimit: 15))
        let live = segments.add(speech.words, next: nil)
        #expect(live.count > 10)
        #expect(FinalGroup.groups(of: live, final: speech.words).map(\.text) == live.map(\.segment.text))
    }
}

@MainActor struct FinalPassTests {
    private static let script = [1.0, 9, 17].flatMap { FakeTimedRecognizer.words("ice cream is good today", from: $0) }

    /// The live part has heard all sound. In one piece, so that its windows are always the same.
    private func spoken(_ recording: TestRecording) async {
        recording.start()
        recording.speak(to: 24, inOnePiece: true)
        await eventually { recording.engine.passes.last??.upperBound == 24 }
    }

    @Test func theFinalTextComesFromAPassOverTheWholeRecording() async {
        let recording = TestRecording(Self.script, seconds: 24)
        await spoken(recording)
        recording.engine.change = { words, _ in words.map { ($0.text == "good" ? "great" : $0.text, $0.start, $0.end) } }
        let before = recording.engine.passes.count
        recording.loop.stop()
        await recording.ended()
        #expect(recording.engine.passes[before]?.lowerBound == 0)
        #expect(recording.confirmed.map(\.text) == Array(repeating: "ice cream is good today", count: 3))
        #expect(recording.finals.first?.map(\.liveIDs) == [[1], [2], [3]])
        #expect(recording.finals.first?.map(\.text) == Array(repeating: "ice cream is great today", count: 3))
    }

    @Test func aCancelDuringTheFinalPassGivesNoFinal() async {
        let recording = TestRecording(Self.script, seconds: 24)
        await spoken(recording)
        recording.engine.hangs = true
        recording.loop.stop()
        await eventually { recording.engine.hanging == 1 }
        recording.loop.cancel()
        await recording.ended()
        #expect(recording.events.last == .cancelled && recording.finals.isEmpty)
        #expect(recording.text == Self.script.map(\.text).joined(separator: " "), "the live text stays")
        recording.engine.letGo()
    }

    @Test func aFailedFinalPassIsNoEmptyText() async {
        let recording = TestRecording(Self.script, seconds: 24)
        await spoken(recording)
        recording.engine.error = TranscriptionError.failed(code: 9)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.events.last == .failed(.engine(code: 9)) && recording.finals.isEmpty)
        #expect(recording.text == Self.script.map(\.text).joined(separator: " "))
    }

    @Test func wordsThatOnlyTheFinalPassHearsGetASegment() async {
        let recording = TestRecording(Self.script, seconds: 8)
        recording.engine.change = { _, _ in [] }
        recording.start()
        recording.speak(to: 8, inOnePiece: true)
        await eventually { recording.engine.passes.last??.upperBound == 8 }
        recording.engine.change = { words, _ in words }
        recording.loop.stop()
        await recording.ended()
        #expect(recording.confirmed.map(\.text) == ["ice cream is good today"])
        #expect(recording.finals == [[FinalGroup(liveIDs: [1], start: recording.confirmed[0].start, end: recording.confirmed[0].end,
                                                 text: "ice cream is good today")]])
    }
}
