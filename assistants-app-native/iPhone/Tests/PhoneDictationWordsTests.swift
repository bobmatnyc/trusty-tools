import XCTest
@testable import Trusty

/// Why: #14218: words were lost when the recognizer started its text again, and a pause ended dictation.
/// What: drives `PhoneVoice` through its debug seam with the result orders iOS can send.
/// Test: this file.
@MainActor final class PhoneDictationWordsTests: XCTestCase {
    private let table = "book a table for two", garage = "call the garage tomorrow"

    /// The words shown after `old`, an optional pause, and the results `new`.
    private func shown(_ old: String, pause: Double?, _ new: String..., mode: PhoneVoice.Mode = .dictation) -> String {
        let voice = PhoneVoice()
        var kept = ""
        voice.onKeep = { kept = $0 }
        voice.simulateRecognition([old], mode: mode)
        if let pause { voice.simulateSilence(seconds: pause) }
        voice.simulateRecognition(new, mode: mode)
        voice.stop()
        return kept
    }

    func testPartialsThatStartAgainAfterAPauseKeepTheEarlierWords() {
        XCTAssertEqual(shown(table, pause: 1, garage), "\(table) \(garage)")
        XCTAssertEqual(shown(table, pause: 1, "call", "call the", garage), "\(table) \(garage)", "growing")
        for (old, new) in [("No", "Order the big one"), ("OK", "Book a table"), ("Hi", "How are you"), ("Yes", "He says so"),
                           ("Call the bank", "Call the garage"), ("Buy milk", "Buy bread"),
                           // In doubt the words stay, here doubled.
                           ("Twenty", "20 minutes"), ("It is twenty five", "It is 25"), ("In", "And")] {
            XCTAssertEqual(shown(old, pause: 1, new), "\(old) \(new)")
            XCTAssertEqual(shown(old, pause: 1, new, mode: .awake), "\(old) \(new)", "conversation")
        }
    }

    func testWithoutAPauseAResultReplacesTheText() {
        for (old, new) in [("Twenty", "20 minutes"), ("It is twenty five", "It is 25"), ("Five hundred", "500"),
                           ("Meet at five thirty", "Meet at 5:30"), ("In", "And"), ("A", "I"), ("Ice", "I saw"),
                           ("8", "ate lunch"), ("wreck a nice", "recognise speech")] {
            for pause in [nil, 0.3] {
                XCTAssertEqual(shown(old, pause: pause, new), new)
                XCTAssertEqual(shown(old, pause: pause, new, mode: .awake), new, "conversation")
            }
        }
    }

    func testTextThatGrowsAcrossAPauseIsNotDoubled() {
        XCTAssertEqual(shown(table, pause: 5, "\(table) tonight"), "\(table) tonight")
        XCTAssertEqual(shown("No", pause: 5, "No, thanks"), "No, thanks")
        XCTAssertEqual(shown("book a table for to", pause: 5, "Book a table for two tonight"), "Book a table for two tonight")
    }

    func testAPauseBeforeAPolishedResultStillCountsForTheNextWords() {
        XCTAssertEqual(shown(table, pause: 1, "Book a table for two.", garage), "Book a table for two. \(garage)")
    }

    func testAudioTimesTellNewWordsFromACorrection() {
        for (old, pause, new, expected) in [
            (PhoneHeard(text: "call the bank", span: 0...1), 0.0, PhoneHeard(text: "call the bank now", span: 6...7),
             "call the bank call the bank now"),
            (PhoneHeard(text: "8", span: 0...0.4), 0, PhoneHeard(text: "ate lunch", span: 0...0.9), "ate lunch"),
            (PhoneHeard(text: "No", span: 0...0.4), 1, PhoneHeard(text: "Order the big one", span: 0...1.2), "No Order the big one")
        ] as [(PhoneHeard, Double, PhoneHeard, String)] {
            let voice = PhoneVoice()
            voice.simulateResults([old], mode: .dictation)
            voice.simulateSilence(seconds: pause)
            voice.simulateResults([new], mode: .dictation)
            XCTAssertEqual(voice.partial, expected)
            voice.stop()
        }
    }

    func testGrowingPartialsAreNotDoubled() {
        let voice = PhoneVoice()
        voice.simulateRecognition(["book", "book a table", table, "\(table) call", "\(table) \(garage)"], mode: .dictation)
        XCTAssertEqual(voice.partial, "\(table) \(garage)")
        voice.stop()
    }

    func testAFinalResultThatRepeatsKeptWordsDoesNotDoubleThem() {
        for last in [garage, "Book a table for two. Call the garage tomorrow.", "Book a table for two."] {
            let voice = PhoneVoice()
            voice.simulateRecognition([table], mode: .dictation)
            voice.simulateSilence(seconds: 1)
            voice.simulateRecognition([garage], mode: .dictation)
            voice.simulateSilence(seconds: 2)
            voice.simulateLastResult(last)
            let words = voice.partial.lowercased().replacingOccurrences(of: ".", with: "")
            XCTAssertEqual(words, "\(table) \(garage)", last)
            voice.stop()
        }
    }

    func testAnEndWithoutTextKeepsTheWordsHeardBefore() {
        for mode in [PhoneVoice.Mode.dictation, .awake] {
            let voice = PhoneVoice()
            var kept: [String] = []
            voice.onKeep = { kept.append($0) }
            voice.simulateRecognition([table], mode: mode)
            voice.simulateLastResult(nil)
            // No pause, so only the closed request keeps the two apart.
            voice.simulateRecognition(["book a table for ten"], mode: mode)
            voice.stop()
            XCTAssertEqual(kept, ["\(table) book a table for ten"])
        }
    }

    func testALateFinalResultKeepsEveryWord() {
        let voice = PhoneVoice()
        var kept: [String] = []
        voice.onKeep = { kept.append($0) }
        voice.simulateRecognition([table], mode: .dictation)
        voice.simulateSilence(seconds: 1)
        voice.simulateRecognition(["call the garage"], mode: .dictation)
        voice.finishDictation()
        XCTAssertTrue(voice.awaitsLastResult)
        voice.simulateLastResult(garage)
        XCTAssertEqual(kept, ["\(table) \(garage)"])
        XCTAssertEqual(voice.mode, .off)
    }

    func testAPauseDoesNotEndDictation() {
        let voice = PhoneVoice()
        voice.onUtterance = { XCTFail("dictation sent " + $0) }
        voice.simulateRecognition([], mode: .dictation)
        voice.simulateSilence(seconds: 20)
        XCTAssertEqual(voice.mode, .dictation, "silence before the first word")
        XCTAssertNil(voice.issue)
        voice.simulateRecognition([table], mode: .dictation)
        voice.simulateSilence(seconds: 5)
        XCTAssertFalse(voice.awaitsLastResult)
        voice.simulateRecognition([garage], mode: .dictation)
        XCTAssertEqual(voice.partial, "\(table) \(garage)")
        voice.stop()
    }

    func testALongDictationStartsANewRequestAndKeepsItsWords() {
        let voice = PhoneVoice()
        voice.simulateRecognition([table], mode: .dictation)
        voice.simulateSilence(seconds: 51)
        XCTAssertLessThan(voice.requestAge, .seconds(10))
        XCTAssertEqual(voice.mode, .dictation)
        voice.simulateRecognition(["book a table for ten"], mode: .dictation)
        XCTAssertEqual(voice.partial, "\(table) book a table for ten")
        voice.stop()
    }

    func testAConversationTurnStillEndsAfterItsPause() {
        let voice = PhoneVoice()
        var sent: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.simulateRecognition([table], mode: .awake)
        voice.simulateSilence(seconds: 1)
        voice.simulateRecognition(["call", garage], mode: .awake)
        voice.simulateSilence(seconds: 1)
        XCTAssertFalse(voice.awaitsLastResult, "1 s")
        voice.simulateSilence(seconds: 0.4)
        XCTAssertTrue(voice.awaitsLastResult, "1.4 s")
        XCTAssertEqual(sent, [])
        voice.simulateLastResult(garage)
        XCTAssertEqual(sent, ["\(table) \(garage)"])
        voice.stop()
    }

    func testAConversationDoesNotSendACorrectionTwice() {
        let voice = PhoneVoice()
        var sent: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.simulateRecognition(["Meet at five thirty", "Meet at 5:30"], mode: .awake)
        voice.simulateSilence(seconds: 1.4)
        XCTAssertTrue(voice.awaitsLastResult)
        voice.simulateLastResult("Meet at 5:30.")
        XCTAssertEqual(sent, ["Meet at 5:30."])
        voice.stop()
    }

    func testARespelledFinalResultAfterThePauseIsSentOnce() {
        let voice = PhoneVoice()
        var sent: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.simulateRecognition(["meet at five thirty"], mode: .awake)
        voice.simulateSilence(seconds: 1.4)
        XCTAssertTrue(voice.awaitsLastResult)
        voice.simulateLastResult("Meet at 5:30.")
        XCTAssertEqual(sent, ["Meet at 5:30."])
        voice.stop()
    }

    func testARespelledFinalResultReplacesTheDictatedWords() async {
        for (old, last) in [("meet at five thirty", "Meet at 5:30."), ("twenty", "20.")] {
            for end in ["tap", "Send", "recognizer"] {
                let voice = PhoneVoice()
                var kept: [String] = []
                voice.onKeep = { kept.append($0) }
                voice.simulateRecognition([old], mode: .dictation)
                voice.simulateSilence(seconds: 1.4)
                var sending: Task<Void, Never>?
                if end == "tap" { voice.dictate() }
                if end == "Send" { // `PhoneVoiceChat.send` waits in this call.
                    sending = Task { await voice.endDictation() }
                    for _ in 0..<1000 where !voice.awaitsLastResult { await Task.yield() }
                }
                XCTAssertEqual(voice.awaitsLastResult, end != "recognizer", end)
                voice.simulateLastResult(last)
                await sending?.value
                voice.stop()
                XCTAssertEqual(kept, [last], end)
            }
        }
    }

    func testAFinalResultWithTimesAddsOnlyLaterWords() {
        for (span, last, expected) in [(4.0...5.0, garage, "\(table) \(garage)"), (0.5...1.5, "Book a table for 2.", "Book a table for 2.")] {
            let voice = PhoneVoice()
            voice.simulateRecognition([], mode: .dictation)
            voice.simulateSilence(seconds: 2)
            voice.simulateRecognition([table], mode: .dictation) // Reported at 2 s.
            voice.simulateSilence(seconds: 3)
            voice.simulateLastResult(last, span: span)
            XCTAssertEqual(voice.partial, expected)
            voice.stop()
        }
    }

    func testARespelledFinalResultKeepsTheEarlierPieces() {
        for last in ["Meet at 5:30.", "Book a table for two. Meet at 5:30."] {
            let voice = PhoneVoice()
            voice.simulateRecognition(["Book a table for two."], mode: .dictation)
            voice.simulateSilence(seconds: 1)
            voice.simulateRecognition(["meet at five thirty"], mode: .dictation)
            voice.simulateSilence(seconds: 1)
            voice.simulateLastResult(last)
            XCTAssertEqual(voice.partial, "Book a table for two. Meet at 5:30.")
            voice.stop()
        }
    }

    func testANumberInDigitsAfterAPauseReplacesItsWords() {
        for (old, new) in [("set a timer for twenty", "set a timer for 20 minutes"),
                           ("remind me at five", "remind me at 5 PM to call"),
                           ("meet at five thirty", "meet at 5:30 tomorrow"),
                           ("send it to a hundred", "send it to 100 people")] {
            XCTAssertEqual(shown(old, pause: 1, new), new)
            let voice = PhoneVoice()
            var sent: [String] = []
            voice.onUtterance = { sent.append($0) }
            voice.simulateRecognition([old], mode: .awake)
            voice.simulateSilence(seconds: 1)
            voice.simulateRecognition([new], mode: .awake)
            voice.simulateSilence(seconds: 1.4)
            voice.simulateLastResult(new)
            XCTAssertEqual(sent, [new], "conversation")
            voice.stop()
        }
    }

    func testDigitsInPlaceOfAnotherWordAreNewWords() {
        for (old, new) in [("Add a meeting", "Add a 3 pm call with Sam"), ("call the bank", "call the 24 hour line"),
                           ("I need a cake", "I need 3 eggs")] {
            XCTAssertEqual(shown(old, pause: 1, new), "\(old) \(new)")
            XCTAssertEqual(shown(old, pause: 1, new, mode: .awake), "\(old) \(new)", "conversation")
        }
    }

    func testAFinalResultThatHoldsBothPiecesRespelledDoesNotDoubleThem() {
        for (first, second, last) in [
            ("meet at five thirty", garage, "Meet at 5:30. Call the garage tomorrow."),
            (table, "wreck a nice beach", "Book a table for two. Recognise speech.")
        ] {
            let voice = PhoneVoice()
            voice.simulateRecognition([first], mode: .dictation)
            voice.simulateSilence(seconds: 1)
            voice.simulateRecognition([second], mode: .dictation)
            voice.simulateSilence(seconds: 1)
            voice.simulateLastResult(last)
            XCTAssertEqual(voice.partial, last)
            voice.stop()
        }
    }
}
