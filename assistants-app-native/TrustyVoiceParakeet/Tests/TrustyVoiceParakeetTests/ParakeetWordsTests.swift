import Testing
@testable import TrustyVoiceParakeet

/// The pieces look like those of FluidAudio 0.18.8: a space where a word begins, times in steps of 80 ms.
struct ParakeetWordsTests {
    private func words(_ text: String, _ pieces: [ParakeetWords.Timed], length: Double = 15) throws -> [ParakeetWords.Timed] {
        try ParakeetWords.words(of: text, pieces: pieces, length: length)
    }

    @Test func piecesBecomeTheWordsOfTheText() throws {
        let found = try words("Hello there, it's 5.", [
            (" Hel", 0.8, 0.96), ("lo", 0.96, 1.12), (" there", 1.2, 1.44), (",", 1.44, 1.52), (" it", 1.6, 1.68),
            ("'", 1.68, 1.68), ("s", 1.68, 1.76), (" ", 1.84, 1.84), ("5", 1.92, 2), (".", 2, 2.08)
        ])
        #expect(found.map(\.text) == ["Hello", "there,", "it's", "5."])
        #expect(found.map(\.start) == [0.8, 1.2, 1.6, 1.92])
        #expect(found.map(\.end) == [1.12, 1.44, 1.76, 2])
    }

    /// A piece without a length ends at the next piece, and a full stop comes late.
    @Test func aPauseIsSeenAsAPause() throws {
        let stretched = try words("one two", [(" one", 1, 4), (" two", 4, 4.08)])
        #expect(stretched[0].end < 1.1)
        let late = try words("one. two", [(" one", 1, 1.16), (".", 3.6, 3.76), (" two", 4, 4.08)])
        #expect(late.map(\.text) == ["one.", "two"] && late[0].end == 1.16)
        let long = try words("one two", [(" one", 1, 1.32), (" two", 1.32, 1.4)])
        #expect(long[0].end == 1.32, "four steps are a real length")
    }

    @Test func timesStayInTheSoundAndInOrder() throws {
        let found = try words("a b c", [(" a", 1, 1.08), (" b", 0.92, 1), (" c", 1.96, 2.2)], length: 2)
        #expect(found.allSatisfy { $0.start <= $0.end && $0.end <= 2 })
        #expect(zip(found, found.dropFirst()).allSatisfy { $0.start <= $1.start })
    }

    @Test func aMissingTimeIsNotInvented() throws {
        let found = try words("a b", [(" a", .nan, .nan), (" b", 1, 1.08)])
        #expect(found[0].start.isNaN && found[0].end.isNaN)
        #expect(found[1].start == 1)
    }

    /// An error, so that the loop tries other sound. Never no words, and never words at a wrong time.
    @Test func piecesThatDoNotFitTheTextAreAnError() throws {
        #expect(throws: ParakeetWords.Mismatch.self) { try words("one two", []) }
        #expect(throws: ParakeetWords.Mismatch.self) { try words("one two", [(" one", 1, 1.08), (" token_7", 2, 2.08)]) }
        #expect(throws: ParakeetWords.Mismatch.self) { try words("", [(" one", 1, 1.08)]) }
        #expect(try words("", []).isEmpty)
    }
}
