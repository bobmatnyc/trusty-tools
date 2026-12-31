import Foundation
import Testing
@testable import SpeakerScore

private func word(_ speaker: String, _ start: Double, _ end: Double) -> ReferenceWord {
    ReferenceWord(speaker: speaker, start: start, end: end, text: "w")
}
private func shown(_ speaker: Int?, _ start: Double, _ end: Double, _ isOverlap: Bool = false) -> ShownTurn {
    ShownTurn(speaker: speaker, start: start, end: end, isOverlap: isOverlap)
}

struct ScoreTests {
    @Test func theBestMappingCountsTheRightWords() {
        // Number 1 has two words of B and one of A; number 2 has three of A; number 3 is one person too many.
        let words = [word("B", 0, 1), word("B", 1, 2), word("A", 2, 3), word("A", 10, 11), word("A", 11, 12), word("A", 12, 13), word("A", 20, 21)]
        let score = Score(shown: [shown(1, 0, 3), shown(2, 10, 13), shown(3, 20, 21)], overlaps: [], reference: Reference(words: words, turns: []))
        #expect(score.speakersFound == 3 && score.speakersReal == 2)
        #expect(score.mapping == [1: "B", 2: "A"])
        #expect(score.wordsRight == 5 && score.words == 7)
    }

    /// The most frequent person of each number alone would give the wrong answer here.
    @Test func theMappingIsOneToOne() {
        #expect(Score.bestMapping([[5, 4], [5, 0]]) == [1, 0])
        #expect(Score.bestMapping([]) == [])
        #expect(Score.bestMapping([[0, 0]]) == [nil])
    }

    @Test func wordsWithoutTurnOrSpeakerAreNotRight() {
        let words = [word("A", 0, 1), word("A", 1.2, 1.6), word("A", 5, 6), word("A", 8, 9)]
        let score = Score(shown: [shown(1, 0, 1), shown(nil, 8, 9)], overlaps: [], reference: Reference(words: words, turns: []))
        #expect(score.wordsRight == 2, "the second word is within half a second")
        #expect(score.wordsWithoutTurn == 1 && score.wordsWithoutSpeaker == 1)
    }

    @Test func aChangeMayBeOneSecondOff() {
        let turns = [("A", 0.0), ("B", 5), ("B", 7), ("A", 10), ("B", 20)].map { ReferenceTurn(speaker: $0.0, start: $0.1, end: $0.1 + 1) }
        let score = Score(shown: [shown(1, 0, 4), shown(2, 5.9, 8), shown(1, 11.1, 12), shown(2, 20, 21)], overlaps: [],
                          reference: Reference(words: [], turns: turns))
        #expect(score.changes == 3 && score.changesShown == 3)
        #expect(score.changesMissed == 1)
    }

    /// Each real change is met here, so the missed ones alone would look good.
    @Test func labelsThatJumpAreCounted() {
        let turns = [ReferenceTurn(speaker: "A", start: 0, end: 10), ReferenceTurn(speaker: "B", start: 10, end: 20)]
        let score = Score(shown: [shown(1, 0, 2), shown(2, 2, 4), shown(1, 4, 6), shown(2, 6, 8), shown(1, 8, 10), shown(2, 10, 20)],
                          overlaps: [], reference: Reference(words: [], turns: turns))
        #expect(score.changesMissed == 0)
        #expect(score.lines.contains { $0.contains("shown 5, without a real one: 4") })
    }

    @Test func overlapIsFoundMissedOrWrong() {
        let words = [word("A", 0, 4), word("B", 3, 5), word("A", 10, 14), word("B", 13, 15), word("A", 20, 22)]
        let score = Score(shown: [shown(1, 0, 5, true), shown(1, 10, 15), shown(1, 20, 22, true)], overlaps: [3.5...4.5, 20...21],
                          reference: Reference(words: words, turns: []))
        #expect(abs(score.overlapFound - 0.5) < 0.001)
        #expect(abs(score.overlapMissed - 1.5) < 0.001)
        #expect(abs(score.overlapWrong - 1.5) < 0.001)
        #expect(score.marksRight == 1 && score.marksMissed == 1 && score.marksWrong == 1)
        #expect(score.lines.count == 6)
    }
}

struct ReferenceTests {
    @Test func aPartCountsFromItsStart() {
        let reference = Reference(words: [word("A", 4, 6), word("A", 6, 7), word("B", 9, 11)],
                                  turns: [ReferenceTurn(speaker: "A", start: 4, end: 7), ReferenceTurn(speaker: "B", start: 20, end: 21)])
        let part = reference.part(from: 5, to: 10)
        #expect(part.words == [word("A", 1, 2)])
        #expect(part.turns == [ReferenceTurn(speaker: "A", start: 0, end: 2)])
    }

    @Test func spansJoinAndMeet() {
        #expect(Spans([1...2, 0...1.5, 2.2...3], closing: 0.3).ranges == [0...3])
        #expect(Spans([0...3, 5...8]).common(with: Spans([2...6, 7...9])).ranges == [2...3, 5...6, 7...8])
    }

    @Test func theAMIFilesAreRead() throws {
        let words = try AMIFiles.words(in: Data("""
            <?xml version="1.0" encoding="ISO-8859-1" standalone="yes"?>
            <nite:root nite:id="M.A.words" xmlns:nite="http://nite.sourceforge.net/">
               <w nite:id="M.A.words0" starttime="5.57" endtime="5.94">Okay</w>
               <w nite:id="M.A.words1" starttime="5.94" endtime="5.94" punc="true">.</w>
               <vocalsound nite:id="M.A.words2" starttime="6" endtime="7" type="laugh"/>
               <w nite:id="M.A.words3">lost</w>
               <w nite:id="M.A.words4" starttime="7.5" endtime="7.8">it&#39;s</w>
            </nite:root>
            """.utf8), speaker: "A")
        #expect(words.map(\.text) == ["Okay", "it's"])
        #expect(words.map(\.start) == [5.57, 7.5])
        let turns = try AMIFiles.turns(in: Data("""
            <nite:root xmlns:nite="http://nite.sourceforge.net/"><segment nite:id="s1" channel="1" transcriber_start="5.5" transcriber_end="8">
            <nite:child href="M.A.words.xml#id(M.A.words0)..id(M.A.words4)"/></segment></nite:root>
            """.utf8), speaker: "A")
        #expect(turns == [ReferenceTurn(speaker: "A", start: 5.5, end: 8)])
        #expect(throws: AMIFiles.Failure.self) { try AMIFiles.words(in: Data("<html>".utf8), speaker: "A") }
    }
}
