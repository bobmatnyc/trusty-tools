import Foundation
import Testing
@testable import FileTranscript

struct SpeakerNameTests {
    private func transcript() -> FileTranscript {
        FileTranscript(words: [word("One", 0, 1), word("two", 2, 3), word("three", 4, 5), word("four", 6, 7), word("five", 9, 10)],
                       segments: [voice("A", 0, 1), voice("B", 2, 3), voice("A", 4, 5), voice("C", 6, 7), voice("A", 6.5, 7)])
    }

    @Test func everyTurnOfTheSpeakerGetsTheNameAndTheCopiesUseIt() {
        var transcript = transcript()
        let before = transcript
        transcript.rename(1, to: "Anna")
        #expect(transcript.turns.map(\.label) == ["Anna", "Speaker 2", "Anna", "Speaker 3", "Speaker not known"])
        #expect(transcript.turns.map(\.speaker) == before.turns.map(\.speaker), "the colour follows the number")
        #expect(transcript.turns[2].copyText == "[0:00:04] Anna: three")
        #expect(transcript.copyText.hasPrefix("[0:00:00] Anna: One\n[0:00:02] Speaker 2: two\n"))
        transcript.rename(3, to: "Ben")
        #expect(transcript.turns[3].copyText == "[0:00:06] Ben (overlap): four")
        transcript.rename(1, to: " \n ")
        transcript.rename(3, to: "")
        #expect(transcript == before)
    }

    @Test func oneNameForTwoSpeakersStaysTwoSpeakers() {
        var transcript = transcript()
        #expect(transcript.repeatedLabels.isEmpty, "one speaker has many turns")
        transcript.rename(1, to: "Anna")
        transcript.rename(2, to: "anna")
        #expect(transcript.turns.map(\.speaker) == [1, 2, 1, 3, nil])
        #expect(transcript.repeatedLabels == ["anna"])
        // A typed name can also look like the label of somebody else.
        transcript.rename(1, to: "Speaker 3")
        transcript.rename(2, to: "Speaker not known")
        #expect(transcript.repeatedLabels == ["Speaker 3", "Speaker not known"])
    }

    @Test(arguments: [
        ("  Anna \n Maria\t", "Anna Maria"), ("a\u{0}b\u{2028}c\u{85}d", "a b c d"), ("O\u{2019}Neil-Smith, J.", "O\u{2019}Neil-Smith, J."),
        ("\u{202E}Anna\u{2066}", "Anna"), ("אנה כהן", "אנה כהן"), ("\u{200F}ليلى", "ليلى"), ("مهرنوش\u{200C}ها", "مهرنوش\u{200C}ها"),
        ("👩\u{200D}💻 Ada", "👩\u{200D}💻 Ada")
    ]) func aNameIsOneCleanLine(typed: String, name: String) {
        #expect(SpeakerName.cleaned(typed).map { Array($0.unicodeScalars) } == Array(name.unicodeScalars))
    }

    @Test func aNameIsNotEmptyAndNotTooLong() {
        for empty in ["", "  ", "\n", "\u{200D}", "\u{202E} "] { #expect(SpeakerName.cleaned(empty) == nil) }
        #expect(SpeakerName.cleaned(String(repeating: "ä", count: 500)) == String(repeating: "ä", count: 40))
        #expect(SpeakerName.cleaned(String(repeating: "a", count: 39) + " b") == String(repeating: "a", count: 39))
        let towers = SpeakerName.cleaned("a" + String(repeating: "\u{301}", count: 5_000))
        #expect(towers?.unicodeScalars.count == 160)
    }

    @Test func aNameThatLooksBlankIsNoName() {
        for blank in ["\u{3164}", "\u{3164} \u{3164}", "\u{115F}\u{1160}", "\u{FFA0}", "\u{2800}", "\u{FE0F}"] {
            #expect(SpeakerName.cleaned(blank) == nil)
        }
        #expect(SpeakerName.cleaned("김\u{3164}") == "김\u{3164}")
    }

    /// Far below a second when the limit comes first, many seconds when it comes last.
    @Test func aHugePasteDoesNotBlock() {
        let paste = "a" + String(repeating: "\u{301}", count: 100_000)
        var name: String?
        let time = ContinuousClock().measure { name = SpeakerName.cleaned(paste) }
        #expect(name?.unicodeScalars.count == 160)
        #expect(time < .seconds(1))
    }
}

@MainActor struct NamingTests {
    private func opened() async throws -> Rig {
        let rig = try Rig()
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        return rig
    }
    private func name(_ text: String, _ turn: Int, _ rig: Rig) throws {
        rig.model.startNaming(try #require(rig.transcript).turns[turn])
        rig.model.typedName = text
        rig.model.saveName()
    }

    @Test func returnKeepsTheNameAndEscChangesNothing() async throws {
        let rig = try await opened()
        let before = try #require(rig.transcript)
        rig.model.startNaming(before.turns[1])
        #expect(rig.model.namingTurn == 1)
        #expect(rig.model.typedName.isEmpty)
        rig.model.typedName = "Ben"
        rig.model.cancelNaming()
        #expect(rig.model.namingTurn == nil)
        #expect(rig.transcript == before)
        try name("Ben", 1, rig)
        #expect(rig.model.namingTurn == nil)
        let named = try #require(rig.transcript)
        #expect(named.turns.map(\.label) == ["Speaker 1", "Ben"])
        rig.model.copyAll()
        rig.model.copy(named.turns[1])
        #expect(rig.clipboard == [named.copyText, "[0:00:02] Ben: Hi"])
        rig.model.startNaming(named.turns[1])
        #expect(rig.model.typedName == "Ben", "the name can be changed")
        rig.model.typedName = ""
        rig.model.saveName()
        #expect(rig.transcript == before)
    }

    @Test func unknownWordsHaveNoName() async throws {
        let rig = try Rig()
        rig.speakers.result = .success([])
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        rig.model.startNaming(try #require(rig.transcript).turns[0])
        #expect(rig.model.namingTurn == nil)
        rig.model.typedName = "Anna"
        rig.model.saveName()
        #expect(rig.transcript?.hasNames == false)
    }

    /// Number 1 is another voice this time.
    @Test func aNewRunOfTheSameFileClearsTheNamesAndSaysSo() async throws {
        let rig = try await opened()
        try name("Anna", 0, rig)
        #expect(!rig.model.hasClearedNames)
        rig.speakers.result = .success([voice("X", 0, 3)])
        rig.model.open(rig.file)
        #expect(rig.model.hasClearedNames)
        rig.model.cancel()
        rig.model.again()
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.hasNames == false)
        #expect(rig.model.hasClearedNames, "also after a cancel")
        try name("Ben", 0, rig)
        #expect(!rig.model.hasClearedNames)
    }

    @Test func anotherFileAndClosingForgetTheNames() async throws {
        let rig = try await opened()
        try name("Anna", 0, rig)
        rig.model.startNaming(try #require(rig.transcript).turns[1])
        rig.model.typedName = "Be"
        let second = rig.folder.appending(path: "second.wav")
        try makeSound(at: second)
        rig.model.open(second)
        #expect(rig.model.namingTurn == nil && rig.model.typedName.isEmpty)
        #expect(!rig.model.hasClearedNames)
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.hasNames == false)
        try name("Anna", 0, rig)
        rig.model.close()
        #expect(rig.model.state == .empty)
        rig.model.open(second)
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.hasNames == false)
        #expect(!rig.model.hasClearedNames)
    }
}
