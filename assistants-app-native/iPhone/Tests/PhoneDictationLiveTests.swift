import XCTest
@testable import Trusty

/// Why: #13703 shows live dictated words in the composer and keeps dictation's single auto-send.
/// What: drives `PhoneVoice` through its debug recognition seam and checks the composer display rules.
/// Test: this file.
@MainActor final class PhoneDictationLiveTests: XCTestCase {
    func testDictationPartialWordsShowInTheComposerDisplay() {
        let voice = PhoneVoice()
        voice.simulateRecognition(["book a", "book a table"], mode: .dictation)
        XCTAssertEqual(voice.partial, "book a table")
        XCTAssertEqual(PhoneDictationLive.composerText(draft: "", partial: voice.partial), "book a table")
    }

    func testTheDraftShowsBeforeTheLiveWordsAndStaysAfterTheSend() {
        let voice = PhoneVoice()
        let draft = "Typed note"
        var sent: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.simulateRecognition(["for tonight"], mode: .dictation)
        XCTAssertEqual(PhoneDictationLive.composerText(draft: draft, partial: voice.partial), "Typed note for tonight")
        voice.simulateTurnEnd()
        XCTAssertEqual(sent, ["for tonight"], "the dictated words send, never the draft")
        XCTAssertEqual(PhoneDictationLive.composerText(draft: draft, partial: voice.partial), draft)
    }

    func testTheDictationFinalSendsOnceAndClearsTheLiveWords() {
        let voice = PhoneVoice()
        var sent: [String] = []
        voice.onUtterance = { [weak voice] words in
            sent.append(words)
            XCTAssertEqual(voice?.partial, "", "live words are gone before the send")
        }
        voice.simulateRecognition(["send the", "send the report"], mode: .dictation)
        voice.simulateTurnEnd()
        voice.simulateTurnEnd()
        XCTAssertEqual(sent, ["send the report"])
        XCTAssertEqual(voice.mode, .off)
        XCTAssertEqual(voice.partial, "")
    }

    func testInteractiveModeExposesNoPartialAndKeepsItsWaveform() {
        let voice = PhoneVoice()
        voice.simulateRecognition(["what is the weather"], mode: .awake)
        XCTAssertEqual(voice.partial, "")
        XCTAssertEqual(PhoneDictationLive.composerText(draft: "", partial: voice.partial), "")
        XCTAssertTrue(PhoneDictationLive.showsWave(mode: .awake))
        XCTAssertFalse(PhoneDictationLive.showsWave(mode: .dictation))
        voice.stop()
    }
}
