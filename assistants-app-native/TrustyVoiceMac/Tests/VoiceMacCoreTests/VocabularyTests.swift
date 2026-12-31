import Foundation
import Testing
@testable import VoiceMacCore

/// The list with these words; no entry may be refused.
func vocabulary(_ words: [(String, [String])]) throws -> Vocabulary {
    try Vocabulary(checking: words.map { VocabularyWord(id: UUID(), spelling: $0.0, spoken: $0.1) })
}

struct VocabularyTests {
    @Test(arguments: [
        ("the cat sat", "the Kat sat"), ("The CAT sat", "The Kat sat"), ("cat", "Kat"),
        ("category, concat, cat_2, cats", "category, concat, cat_2, cats"),
        ("(cat), \"cat\"! cat? cat.", "(Kat), \"Kat\"! Kat? Kat."), ("'cat' cat\u{2014}cat", "'Kat' Kat\u{2014}Kat"),
        // The word stays the same word with an s.
        ("the cat's tail, the cat\u{2019}s tail", "the Kat's tail, the Kat\u{2019}s tail"),
        // One word, or a name in a computer.
        ("cat-like, tom-cat, cat'll, o'cat, cat.com, me@cat", "cat-like, tom-cat, cat'll, o'cat, cat.com, me@cat"),
        ("cat - cat", "Kat - Kat"), ("a\ncat\r\n\tcat  b", "a\nKat\r\n\tKat  b")
    ] as [(String, String)]) func onlyAWholeWordIsReplaced(text: String, wanted: String) throws {
        #expect(try vocabulary([("Kat", ["cat"])]).applied(to: text) == wanted)
    }

    @Test(arguments: [
        ("open trusty voice, now", "open TrustyVoice, now"), ("Trusty\nvoice", "TrustyVoice"), ("trusty   Voice", "TrustyVoice"),
        ("trusty, voice", "trusty, voice"), ("trusty-voice", "trusty-voice"), ("trusty voices", "trusty voices"),
        ("rock\u{2019}n roll", "Rock & Roll"), ("say well-known now", "say Well Known now"),
        ("MU\u{308}LLER und Müller", "Mueller und Mueller"), ("Mullerin, muller, Müllerin", "Mullerin, muller, Müllerin"),
        ("3 and 3.5 and 3:30 and 1,3", "three and 3.5 and 3:30 and 1,3")
    ] as [(String, String)]) func phrasesAndMarksAreFound(text: String, wanted: String) throws {
        let list = try vocabulary([("TrustyVoice", ["trusty voice"]), ("Rock & Roll", ["rock'n roll"]),
                                   ("Well Known", ["well-known"]), ("Mueller", ["müller"]), ("three", ["3"])])
        #expect(list.applied(to: text) == wanted)
    }

    @Test func theLongestFormWinsAlsoWhenItStartsLater() throws {
        let list = try vocabulary([("Kat", ["cat"]), ("CatFood", ["cat food"]), ("Bowl", ["food bowl today"])])
        #expect(list.applied(to: "cat food and cat") == "CatFood and Kat")
        #expect(list.applied(to: "cat food bowl today") == "Kat Bowl")
    }

    @Test func aReplacementNeverStartsAnother() throws {
        let list = try vocabulary([("two", ["one"]), ("three", ["two"]), ("one", ["three"]), ("one x", ["y"])])
        #expect(list.applied(to: "one two three y") == "two three one one x")
        #expect(try vocabulary([("New York", ["new"]), ("X", ["york city"])]).applied(to: "new city") == "New York city")
    }

    /// Without this "Trusty Voice Mac" would become "Trusty Voice Mac Mac".
    @Test func aWordThatIsRightAlreadyStays() throws {
        let list = try vocabulary([("Trusty Voice Mac", ["trusty voice", "voice mac"]), ("Kubernetes", ["kubernetes"])])
        #expect(list.applied(to: "Trusty Voice Mac and trusty voice") == "Trusty Voice Mac and Trusty Voice Mac")
        #expect(list.applied(to: "kubernetes Kubernetes") == "Kubernetes Kubernetes")
    }

    @Test func withoutAMatchEveryByteStays() throws {
        let text = "e\u{301}  \u{A0}a\r\nb\u{200D} \u{FEFF}👩‍💻 Mu\u{308}ller \u{2019}\t"
        let other = try vocabulary([("Kat", ["cat"])]), empty = Vocabulary()
        #expect(Array(empty.applied(to: text).utf8) == Array(text.utf8))
        #expect(Array(other.applied(to: text).utf8) == Array(text.utf8))
        #expect(Array(other.applied(to: text + "cat").utf8) == Array((text + "Kat").utf8), "the rest of the text too")
        #expect(empty.applied(to: "").isEmpty && other.applied(to: "").isEmpty)
    }

    @Test func aFormThatCannotWorkIsRefusedWithASentence() throws {
        var list = try vocabulary([("Claude", ["cloud", "clod"])])
        let before = list
        func add(_ spelling: String, _ spoken: [String]) -> VocabularyProblem? {
            list.put(VocabularyWord(id: UUID(), spelling: spelling, spoken: spoken))
        }
        let long = String(repeating: "a", count: Vocabulary.maximumCharacters + 1)
        let found: [VocabularyProblem?] = [
            add(" \n", ["x"]), add("Kat", ["cat", " "]), add("Kat", ["..."]), add("Kat", ["Kat "]), add("Kat", ["cat", "CAT"]),
            add("Wolke", ["CLOUD"]), add("Claude", ["klod"]), add(long, []), add("Kat", [long])]
        #expect(found == [.emptyWord, .emptyForm, .noLetter("..."), .isTheWord("Kat"), .twice("CAT"),
                          .usedBy("Claude", form: "CLOUD"), .wordExists("Claude"), .tooLong, .tooLong])
        #expect(list == before)
        for problem in found { #expect(problem?.line.hasSuffix(".") == true) }
        #expect(VocabularyProblem.usedBy("Claude", form: "CLOUD").line.contains("Claude"))
    }

    @Test func aWordIsChangedAndRemoved() throws {
        var list = try vocabulary([("Claude", ["cloud"]), ("Kat", [])])
        var word = list.words[0]
        word.spoken = ["cloud", "  clod\n"]
        let problem = list.put(word)
        #expect(problem == nil, "its own forms are not in its way")
        #expect(list.words.count == 2 && list.words[0].spoken == ["cloud", "clod"])
        #expect(list.applied(to: "clod kat") == "Claude kat", "a word without a form changes nothing")
        list.remove(word.id)
        #expect(list.applied(to: "clod cloud") == "clod cloud" && list.words.count == 1)
    }

    /// A line break in a word could send a message.
    @Test func aWordIsOneLine() throws {
        #expect(try vocabulary([("a\nb\u{7}", ["cat"])]).applied(to: "cat") == "a b")
    }
}
