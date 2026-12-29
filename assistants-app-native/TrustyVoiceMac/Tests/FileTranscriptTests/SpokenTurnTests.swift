import Foundation
import Testing
@testable import FileTranscript

struct SpokenTurnTests {
    private let words = [word("One", 0, 1), word(" two", 1, 2), word(" three", 3, 4), word(" four", 7, 8)]

    @Test func aTurnWhereTwoVoicesMeetIsMarked() {
        let transcript = FileTranscript(words: words, segments: [voice("A", 0, 2.5), voice("B", 2.4, 4.5), voice("A", 6, 9), voice("B", 7, 7.2)])
        #expect(transcript.turns.map(\.speaker) == [1, 2, 1])
        #expect(transcript.turns.map(\.isOverlap) == [false, false, true], "the first overlap is in the pause between two turns")
        #expect(transcript.overlaps == [2.4...2.5, 7...7.2])
    }

    @Test func touchingSegmentsAndOneVoiceTwiceAreNoOverlap() {
        #expect(FileTranscript.overlaps(of: [voice("A", 0, 2), voice("B", 2, 4), voice("A", 4, 6), voice("A", 5, 7)]).isEmpty)
        #expect(FileTranscript.overlaps(of: [voice("A", 0, 0.1 + 0.2), voice("B", 0.3, 1)]).isEmpty, "only a rounding error")
    }

    @Test func overlapsAreInOrderAndWithoutRepetitions() {
        let segments = [voice("C", 3, 4), voice("A", 0, 10), voice("B", 2, 5), voice("B", 8, 9)]
        #expect(FileTranscript.overlaps(of: segments) == [2...5, 8...9])
    }

    @Test func labelsCountByFirstAppearanceAndUnknownStaysUnknown() {
        let transcript = FileTranscript(words: words, segments: [voice("S7", 0, 2.5), voice("S1", 6, 9)])
        #expect(transcript.turns.map(\.label) == ["Speaker 1", "Speaker not known", "Speaker 2"])
    }

    /// Even a voice from the first moment on does not get it.
    @Test func textWithoutAnyTimeIsKeptWithoutASpeaker() {
        let words = TimedPiece.words(from: [TimedPiece(text: "Hello", start: nil, end: nil), TimedPiece(text: " there", start: nil, end: nil)])
        let transcript = FileTranscript(words: words, segments: [voice("A", 0, 5), voice("B", 0, 5)])
        #expect(transcript.copyText == "[0:00:00] Speaker not known: Hello there")
        #expect(TimedPiece.words(from: [TimedPiece(text: " ", start: nil, end: nil)]).isEmpty)
    }

    @Test func moreThanEightSpeakersKeepTheirNumbers() {
        let words = (0..<40).map { word("w\($0)", Double($0), Double($0) + 0.9) }
        let segments = (0..<40).map { voice("V\($0 % 20)", Double($0), Double($0) + 0.9) }
        #expect(FileTranscript(words: words, segments: segments).turns.map(\.speaker) == (0..<40).map { $0 % 20 + 1 })
    }

    @Test func copiesKeepTimeLabelMarkAndText() {
        let transcript = FileTranscript(words: [word("Yes", 0, 1), word("No", 3_725.5, 3_726), word("So", 3_730, 3_731)],
                                        segments: [voice("A", 0, 2), voice("B", 3_725, 3_727), voice("A", 3_725.6, 3_726)])
        #expect(transcript.turns[1].copyText == "[1:02:05] Speaker 2 (overlap): No")
        #expect(transcript.copyText == """
            [0:00:00] Speaker 1: Yes
            [1:02:05] Speaker 2 (overlap): No
            [1:02:10] Speaker not known: So
            """)
    }
}

struct SpeakerColorTests {
    /// The contrast of WCAG 2.
    private func contrast(_ one: UInt32, _ two: UInt32) -> Double {
        func light(_ color: UInt32) -> Double {
            func part(_ shift: UInt32) -> Double {
                let value = Double((color >> shift) & 0xFF) / 255
                return value <= 0.03928 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4)
            }
            return 0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
        }
        let (a, b) = (light(one), light(two))
        return (max(a, b) + 0.05) / (min(a, b) + 0.05)
    }

    @Test func everyColourIsReadableInLightAndDark() {
        for color in SpeakerColor.all {
            #expect(contrast(color.light, 0xFFFFFF) >= 4.5)
            #expect(contrast(color.dark, 0x2A2A2A) >= 4.5, "lighter than the dark background of a window")
        }
    }

    @Test func aSpeakerKeepsOneColourAndOthersDiffer() {
        #expect(Set((1...12).map { SpeakerColor.of($0) }).count == 12)
        #expect(SpeakerColor.of(3) == SpeakerColor.of(3))
        #expect((1...100).allSatisfy { SpeakerColor.of($0) != nil })
        #expect(SpeakerColor.of(nil) == nil)
    }
}
