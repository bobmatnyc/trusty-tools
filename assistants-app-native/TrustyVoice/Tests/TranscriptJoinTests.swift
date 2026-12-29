import Testing
@testable import TrustyVoice

struct TranscriptJoinTests {
    private func word(_ text: String, _ start: Double, _ end: Double) -> TimedWord { TimedWord(text: text, start: start, end: end) }
    private func voice(_ speaker: String, _ start: Double, _ end: Double) -> SpeakerSegment {
        SpeakerSegment(speaker: speaker, start: start, end: end)
    }
    private func speakers(_ words: [TimedWord], _ segments: [SpeakerSegment]) -> [Int?] {
        Transcript(words: words, segments: segments).lines.map(\.speaker)
    }

    /// The engine's names and its order do not matter.
    @Test func labelsAreNumberedInTheOrderOfFirstSpeech() {
        let transcript = Transcript(words: [word("Hello", 1, 2), word(" Hi", 3, 4), word(" again", 5, 6)],
                                    segments: [voice("S1", 2.5, 4.5), voice("S9", 0, 2.4), voice("S9", 4.6, 7)])
        #expect(transcript.lines == [
            .init(speaker: 1, start: 1, end: 2, text: "Hello"),
            .init(speaker: 2, start: 3, end: 4, text: "Hi"),
            .init(speaker: 1, start: 5, end: 6, text: "again"),
        ])
        #expect(transcript.hasSpeakers)
    }

    /// A voice without words, such as a cough, takes no number.
    @Test func aVoiceWithoutWordsLeavesNoHoleInTheNumbers() {
        #expect(speakers([word("a", 5, 6), word("b", 8, 9)], [voice("X", 0, 1), voice("Y", 5, 6), voice("Z", 8, 9)]) == [1, 2])
    }

    @Test func aWordWithoutASegmentGetsNoSpeaker() {
        #expect(speakers([word("a", 0, 1), word("b", 1.2, 1.4), word("c", 2, 3)], [voice("A", 0, 1), voice("A", 2, 3)]) == [1, nil, 1])
        #expect(speakers([word("a", 0, 1)], []) == [nil], "the engine found nobody")
    }

    @Test func aWordAcrossTwoSegmentsBelongsToTheLongerPart() {
        let segments = [voice("A", 0, 1.3), voice("B", 1.3, 3)]
        #expect(speakers([word("a", 0, 1), word("b", 1, 2)], segments) == [1, 2])
        #expect(speakers([word("a", 0, 1), word("b", 1, 1.5)], segments) == [1])
        // A tie: the current speaker goes on.
        #expect(speakers([word("a", 0, 1), word("b", 1.1, 1.5)], segments) == [1])
    }

    @Test func inOverlappingSegmentsTheCurrentSpeakerGoesOn() {
        let segments = [voice("A", 0, 4), voice("B", 2, 6)]
        #expect(speakers([word("a", 1, 2), word("b", 2.5, 3), word("c", 4.5, 5), word("d", 5, 6)], segments) == [1, 2])
        #expect(Transcript(words: [word("x", 2.5, 3)], segments: segments).lines.map(\.speaker) == [1], "the first one started")
        // B is current here, so the overlap stays with B.
        #expect(speakers([word("b", 0, 1), word("c", 2, 3)], [voice("B", 0, 3), voice("A", 1.5, 4)]) == [1])
    }

    /// A long segment that started early is still found after short ones have ended.
    @Test func aLongSegmentOutlivesShortOnes() {
        #expect(speakers([word("a", 0, 1), word("b", 5, 6)], [voice("A", 0, 10), voice("B", 0.9, 1)]) == [1, 1])
    }

    @Test func oneSpeakerIsOneLineUntilAPauseOrTheLimit() {
        let words = [word("One", 0, 1), word(" two", 1, 2), word(" three", 4.5, 5)]
        let transcript = Transcript(words: words, segments: [voice("A", 0, 9)])
        #expect(transcript.lines.map(\.text) == ["One two", "three"])
        #expect(transcript.lines.map(\.speaker) == [1, 1])
        let long = (0..<120).map { word(" w", Double($0), Double($0) + 1) }
        #expect(Transcript(words: long, segments: [voice("A", 0, 120)]).lines.map(\.start) == [0, 60])
    }

    @Test func noSpeechIsAnEmptyTranscript() {
        #expect(Transcript(words: [], segments: [voice("A", 0, 1)]).lines.isEmpty)
        #expect(Transcript(words: [word(" ", 0, 1)], segments: nil).lines.isEmpty)
    }

    @Test func withoutAnEngineNobodyIsNamed() {
        let transcript = Transcript(words: [word("a", 0, 1), word(" b", 1, 2)], segments: nil)
        #expect(!transcript.hasSpeakers)
        #expect(transcript.lines == [.init(speaker: nil, start: 0, end: 2, text: "a b")])
    }

    @Test func wordsWithoutALengthAndUnsortedWordsWork() {
        #expect(speakers([word("b", 3, 3), word("a", 1, 1)], [voice("B", 3, 4), voice("A", 0, 2), voice("C", 2, 2)]) == [1, 2])
    }

    @Test func theHeadingNeverInventsASpeaker() {
        func heading(_ speaker: Int?, _ hasSpeakers: Bool) -> String {
            Transcript.Line(speaker: speaker, start: 0, end: 1, text: "").heading(hasSpeakers: hasSpeakers)
        }
        #expect(heading(2, true).hasPrefix("Speaker 2,"))
        #expect(heading(nil, true).hasPrefix("Speaker not known,"))
        #expect(!heading(nil, false).contains("Speaker"))
    }

    @Test func wordsKeepTextWithoutATime() {
        let pieces = [TimedPiece(text: " ", start: nil, end: nil), TimedPiece(text: "Yes", start: 1, end: 2),
                      TimedPiece(text: ", ", start: nil, end: nil), TimedPiece(text: "no", start: 2, end: .nan),
                      TimedPiece(text: "so", start: 3, end: 4)]
        #expect(TimedPiece.words(from: pieces) == [word(" Yes, no", 1, 2), word("so", 3, 4)])
        #expect(TimedPiece.words(from: []).isEmpty)
        #expect(TimedPiece.words(from: [TimedPiece(text: " ", start: nil, end: nil)]).isEmpty)
    }

    /// Even a voice from the first moment on does not get it.
    @Test func textWithoutAnyTimeIsKeptWithoutASpeaker() {
        let words = TimedPiece.words(from: [TimedPiece(text: "Hello", start: nil, end: nil), TimedPiece(text: " there", start: nil, end: nil)])
        let lines = Transcript(words: words, segments: [voice("A", 0, 5)]).lines
        #expect(lines.map(\.text) == ["Hello there"])
        #expect(lines.map(\.speaker) == [nil])
    }
}
