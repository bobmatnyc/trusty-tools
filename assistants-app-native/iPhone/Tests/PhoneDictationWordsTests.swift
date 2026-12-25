import XCTest
@testable import Trusty

/// Why: #14218: words were lost when the recognizer started its text again, and a pause ended dictation.
/// What: drives `PhoneVoice` through its debug seam with the result orders iOS can send.
/// Test: this file.
@MainActor final class PhoneDictationWordsTests: XCTestCase {
    private let table = "book a table for two", garage = "call the garage tomorrow"

    func testPartialsThatStartAgainKeepTheEarlierWords() {
        let voice = PhoneVoice()
        voice.simulateRecognition([table, garage], mode: .dictation)
        XCTAssertEqual(voice.partial, "\(table) \(garage)", "without times")
        voice.stop()
        // As it comes in use: the new text starts with one word and grows.
        voice.simulateRecognition([table, "call", "call the", garage], mode: .dictation)
        XCTAssertEqual(voice.partial, "\(table) \(garage)", "growing")
        voice.stop()
        voice.simulateResults([PhoneHeard(text: "call the bank", span: 0...1), PhoneHeard(text: "call the garage", span: 6...7)],
                              mode: .dictation)
        XCTAssertEqual(voice.partial, "call the bank call the garage", "the same first words, later in the audio")
        voice.stop()
    }

    func testGrowingPartialsAreNotDoubled() {
        let voice = PhoneVoice()
        voice.simulateRecognition(["book", "book a table", table, "\(table) call", "\(table) \(garage)"], mode: .dictation)
        XCTAssertEqual(voice.partial, "\(table) \(garage)")
        voice.stop()
    }

    func testACorrectionStillReplacesTheText() {
        let voice = PhoneVoice()
        voice.simulateRecognition(["wreck a nice", "recognise", "recognise speech"], mode: .dictation)
        XCTAssertEqual(voice.partial, "recognise speech", "without times")
        voice.stop()
        voice.simulateResults([PhoneHeard(text: "8", span: 0...0.4), PhoneHeard(text: "ate lunch", span: 0...0.9)], mode: .dictation)
        XCTAssertEqual(voice.partial, "ate lunch", "the same audio, other letters")
        voice.stop()
    }

    func testAFinalResultThatRepeatsKeptWordsDoesNotDoubleThem() {
        for last in [garage, "Book a table for two. Call the garage tomorrow.", "Book a table for two."] {
            let voice = PhoneVoice()
            voice.simulateRecognition([table, garage], mode: .dictation)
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
            // Resembles the text before it, so only the closed request keeps the two apart.
            voice.simulateRecognition(["book a table for ten"], mode: mode)
            voice.stop()
            XCTAssertEqual(kept, ["\(table) book a table for ten"])
        }
    }

    func testALateFinalResultKeepsEveryWord() {
        let voice = PhoneVoice()
        var kept: [String] = []
        voice.onKeep = { kept.append($0) }
        voice.simulateRecognition([table, "call the garage"], mode: .dictation)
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
        voice.simulateRecognition([table, garage], mode: .awake)
        voice.simulateSilence(seconds: 1)
        XCTAssertFalse(voice.awaitsLastResult, "1 s")
        voice.simulateSilence(seconds: 0.4)
        XCTAssertTrue(voice.awaitsLastResult, "1.4 s")
        XCTAssertEqual(sent, [])
        voice.simulateLastResult(garage)
        XCTAssertEqual(sent, ["\(table) \(garage)"])
        voice.stop()
    }
}
