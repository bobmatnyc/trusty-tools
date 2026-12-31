import Testing
@testable import TrustyVoiceKit

/// The result orders that iOS can send. The cases come from the Trusty Assistants app.
struct DictationWordsTests {
    private let table = "book a table for two", garage = "call the garage tomorrow"

    /// The words after `old`, a pause in seconds, and the results `new` close together.
    private func shown(_ old: String, pause: Double, _ new: String...) -> String {
        var transcript = DictationTranscript()
        transcript.observe(.init(text: old), paused: false, reported: 0)
        for (index, text) in new.enumerated() {
            transcript.observe(.init(text: text), paused: index == 0 && pause >= 0.7, reported: pause)
        }
        return transcript.words
    }

    @Test func partialsThatStartAgainAfterAPauseKeepTheEarlierWords() {
        #expect(shown(table, pause: 1, garage) == "\(table) \(garage)")
        #expect(shown(table, pause: 1, "call", "call the", garage) == "\(table) \(garage)")
        for (old, new) in [("No", "Order the big one"), ("OK", "Book a table"), ("Hi", "How are you"),
                           ("Call the bank", "Call the garage"), ("Buy milk", "Buy bread"),
                           // In doubt the words stay, here doubled.
                           ("Twenty", "20 minutes"), ("It is twenty five", "It is 25"), ("In", "And")] {
            #expect(shown(old, pause: 1, new) == "\(old) \(new)")
        }
    }

    @Test func withoutAPauseAResultReplacesTheText() {
        for (old, new) in [("Twenty", "20 minutes"), ("It is twenty five", "It is 25"), ("Five hundred", "500"),
                           ("Meet at five thirty", "Meet at 5:30"), ("In", "And"), ("A", "I"),
                           ("8", "ate lunch"), ("wreck a nice", "recognise speech")] {
            #expect(shown(old, pause: 0.3, new) == new)
        }
    }

    @Test func growingTextIsNotDoubled() {
        #expect(shown("book", pause: 0, "book a table", table, "\(table) \(garage)") == "\(table) \(garage)")
        #expect(shown(table, pause: 5, "\(table) tonight") == "\(table) tonight")
        #expect(shown("No", pause: 5, "No, thanks") == "No, thanks")
        #expect(shown("book a table for to", pause: 5, "Book a table for two tonight") == "Book a table for two tonight")
    }

    @Test func aPauseBeforeAPolishedResultStillCountsForTheNextWords() {
        #expect(shown(table, pause: 1, "Book a table for two.", garage) == "Book a table for two. \(garage)")
    }

    @Test func aNumberInDigitsAfterAPauseReplacesItsWords() {
        for (old, new) in [("set a timer for twenty", "set a timer for 20 minutes"),
                           ("remind me at five", "remind me at 5 PM to call"),
                           ("send it to a hundred", "send it to 100 people")] {
            #expect(shown(old, pause: 1, new) == new)
        }
    }

    @Test func digitsInPlaceOfAnotherWordAreNewWords() {
        for (old, new) in [("Add a meeting", "Add a 3 pm call with Sam"), ("call the bank", "call the 24 hour line"),
                           ("I need a cake", "I need 3 eggs")] {
            #expect(shown(old, pause: 1, new) == "\(old) \(new)")
        }
    }

    @Test func audioTimesTellNewWordsFromACorrection() {
        let cases: [(RecognitionResult, Bool, RecognitionResult, String)] = [
            (.init(text: "call the bank", span: 0...1), false, .init(text: "call the bank now", span: 6...7),
             "call the bank call the bank now"),
            (.init(text: "8", span: 0...0.4), false, .init(text: "ate lunch", span: 0...0.9), "ate lunch"),
            (.init(text: "No", span: 0...0.4), true, .init(text: "Order the big one", span: 0...1.2), "No Order the big one")
        ]
        for (old, paused, new, expected) in cases {
            var transcript = DictationTranscript()
            transcript.observe(old, paused: false, reported: 0)
            transcript.observe(new, paused: paused, reported: 0)
            #expect(transcript.words == expected)
        }
    }

    // MARK: Last results

    /// The words after `parts`, each after a pause, and a last result after another pause.
    private func ended(_ parts: [String], last: String, span: ClosedRange<Double>? = nil) -> String {
        var transcript = DictationTranscript()
        for (index, part) in parts.enumerated() {
            transcript.observe(.init(text: part), paused: index > 0, reported: 2)
        }
        transcript.observe(.init(text: last, span: span, isFinal: true), paused: true, reported: 5)
        return transcript.words
    }

    @Test func aRespelledLastResultReplacesTheWords() {
        #expect(ended(["meet at five thirty"], last: "Meet at 5:30.") == "Meet at 5:30.")
        #expect(ended(["twenty"], last: "20.") == "20.")
    }

    @Test func aLastResultThatRepeatsKeptWordsDoesNotDoubleThem() {
        for last in [garage, "Book a table for two. Call the garage tomorrow.", "Book a table for two."] {
            let words = ended([table, garage], last: last)
            #expect(words.lowercased().filter { $0 != "." } == "\(table) \(garage)")
        }
    }

    @Test func aRespelledLastResultKeepsTheEarlierPieces() {
        for last in ["Meet at 5:30.", "Book a table for two. Meet at 5:30."] {
            #expect(ended(["Book a table for two.", "meet at five thirty"], last: last)
                    == "Book a table for two. Meet at 5:30.")
        }
        #expect(ended([table, "wreck a nice beach"], last: "Book a table for two. Recognise speech.")
                == "Book a table for two. Recognise speech.")
    }

    @Test func aLastResultWithTimesAddsOnlyLaterWords() {
        #expect(ended([table], last: garage, span: 4...5) == "\(table) \(garage)")
        #expect(ended([table], last: "Book a table for 2.", span: 0.5...1.5) == "Book a table for 2.")
    }
}
