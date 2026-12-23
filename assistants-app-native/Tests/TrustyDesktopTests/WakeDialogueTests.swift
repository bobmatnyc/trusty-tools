import XCTest
@testable import TrustyDesktop

final class WakeDialogueTests: XCTestCase {
    @MainActor func testOnlyOptedInStandbyKeepsListeningInBackground() {
        XCTAssertTrue(WakeDialogue.canListen(enabled: true, available: true, standby: true, foreground: false, ownsDraft: false))
        XCTAssertFalse(WakeDialogue.canListen(enabled: true, available: true, standby: false, foreground: false, ownsDraft: true))
        XCTAssertFalse(WakeDialogue.canListen(enabled: false, available: true, standby: true, foreground: false, ownsDraft: true))
        XCTAssertFalse(WakeDialogue.canListen(enabled: true, available: false, standby: true, foreground: false, ownsDraft: true))
    }

    func testRepeatedClippedPlaybackStaysHidden() {
        XCTAssertEqual(WakeUtterance.excludingEcho("Read read", playback: "I'm ready for a conversation"), "")
        XCTAssertEqual(WakeUtterance.excludingEcho("hold on", playback: "I'm ready for a conversation"), "hold on")
    }

    func testMeterDistinguishesSilenceVoiceAndMissingBuffers() {
        var sample = MicrophoneSample()
        let now = ContinuousClock.now
        XCTAssertNil(sample.bars(at: now))
        sample.record(0, at: now)
        XCTAssertEqual(sample.bars(at: now), 0)
        sample.record(0.1, at: now)
        XCTAssertEqual(sample.bars(at: now), 4)
        XCTAssertNil(sample.bars(at: now + .seconds(2)))
    }

    func testWakeAfterPauseInAnOngoingRecognitionResult() {
        let text = "We can wait. Hey! Trustee, are you there?"
        let offset = (text as NSString).range(of: "Hey").location
        let spoken = WakeUtterance.addressedText(text, afterPausesAt: [offset])
        var turn = WakeUtterance()
        turn.transcribe(spoken ?? "")
        XCTAssertEqual(turn.words, "are you there?")
        XCTAssertNil(WakeUtterance.addressedText("She said hey trusty yesterday", afterPausesAt: []))
    }

    func testStandbyRejectsReplyInvitationsUntilAddressed() {
        var turn = WakeUtterance()
        for speech in ["Tell the other agent", "Hey Siri, open chat", "We talked about Hey Trusty"] {
            turn.inviteFollowUp(wakeOnly: true)
            turn.transcribe(speech)
            XCTAssertFalse(turn.awake)
            XCTAssertTrue(turn.words.isEmpty)
            turn.nextRecognition()
        }
        turn.inviteFollowUp(wakeOnly: true)
        turn.transcribe("Hey Trusty, pick up here")
        XCTAssertTrue(turn.awake)
        XCTAssertEqual(turn.words, "pick up here")
    }

    func testStandbySupportsStandaloneWakeThenFollowUp() {
        var turn = WakeUtterance()
        turn.inviteFollowUp(wakeOnly: true)
        turn.transcribe("Hey Trusty!")
        XCTAssertTrue(turn.awake)
        XCTAssertTrue(turn.words.isEmpty)
        turn.nextRecognition()
        turn.inviteFollowUp(wakeOnly: false)
        turn.transcribe("Where were we?")
        XCTAssertEqual(turn.words, "Where were we?")
    }

    func testExplicitWakeAppendsToDraftAndProtectsLaterEdits() {
        var turn = WakeUtterance()
        XCTAssertEqual(turn.updateDraft(with: "Hey Trusty", current: "First thought."), "First thought.")
        turn.nextRecognition()
        XCTAssertEqual(turn.updateDraft(with: "Another thought.", current: "First thought."), "First thought. Another thought.")
        XCTAssertEqual(turn.originalDraft, "First thought.")
        XCTAssertNil(turn.updateDraft(with: "Late revision", current: "My manual edit"))
    }

    func testManualCaptureSkipsWakeFragmentsAndPreservesDraft() {
        var turn = WakeUtterance()
        turn.startManually(draft: "Existing text.")
        for partial in ["Hey", "Hey trust", "Hey Trustee trust", "Hey Trustee, hey trusty"] {
            XCTAssertEqual(turn.updateDraft(with: partial, current: "Existing text."), "Existing text.")
        }
        XCTAssertTrue(turn.awake)
        XCTAssertEqual(turn.updateDraft(with: "Hey Trustee, hey Trusty, show my notes", current: "Existing text.", final: true),
                       "Existing text. show my notes")
        turn.startManually(draft: "")
        XCTAssertEqual(turn.updateDraft(with: "show my notes", current: ""), "show my notes")
    }

    func testShortMisheardPlaybackUsesRecognitionAlternatives() {
        let reply = "I’m here and ready for an extended voice conversation."
        XCTAssertEqual(WakeUtterance.excludingEcho("I cheer", alternatives: ["I’m here"], playback: reply), "")
        XCTAssertEqual(WakeUtterance.excludingEcho("hold on", alternatives: ["hold one"], playback: reply), "hold on")
        XCTAssertEqual(WakeUtterance.excludingEcho("I cheer", alternatives: ["I’m here"], playback: ""), "I cheer")
    }

    func testPlaybackEchoIsIgnoredButAnInterruptionSurvives() {
        let spoken = "The earlier train leaves at eight."
        XCTAssertEqual(WakeUtterance.excludingEcho("train leaves at eight", playback: spoken), "")
        XCTAssertEqual(WakeUtterance.excludingEcho("at eight actually use the bus", playback: spoken), "actually use the bus")
        XCTAssertEqual(WakeUtterance.excludingEcho("Wait, make it tomorrow", playback: spoken), "Wait, make it tomorrow")
    }

    func testFiltersAmbientSpeechAndUsesLatestRevision() {
        var turn = WakeUtterance()
        for text in ["Someone said hey Trusty yesterday", "Hey trustworthy"] {
            turn.transcribe(text)
            XCTAssertFalse(turn.awake)
            XCTAssertEqual(turn.words, "")
        }
        turn.transcribe("Hey, Trusty, what")
        turn.transcribe("Hey Trusty, what time is it?")
        XCTAssertTrue(turn.awake)
        XCTAssertEqual(turn.words, "what time is it?")
    }

    func testRevisedWakeDetectionDoesNotArmNextUtterance() {
        var turn = WakeUtterance()
        turn.transcribe("Hey Trustee")
        XCTAssertTrue(turn.awake)
        turn.transcribe("A trusty friend")
        turn.nextRecognition()
        turn.transcribe("unrelated conversation")
        XCTAssertFalse(turn.awake)
        XCTAssertEqual(turn.words, "")
    }

    func testInvitedFollowUpAcceptsDirectSpeechOrWakePrefix() {
        var turn = WakeUtterance()
        turn.inviteFollowUp()
        turn.transcribe("Tell me more")
        XCTAssertEqual(turn.words, "Tell me more")
        turn.transcribe("Hey Trusty, tell me more")
        XCTAssertEqual(turn.words, "tell me more")
        turn = WakeUtterance()
        turn.transcribe("Tell me more")
        XCTAssertTrue(turn.words.isEmpty)
    }

    func testQuestionCanFollowStandaloneWakePhrase() {
        var turn = WakeUtterance()
        turn.transcribe("Hey Trusty!")
        XCTAssertTrue(turn.words.isEmpty)
        turn.nextRecognition()
        turn.transcribe("Read my last message.")
        XCTAssertEqual(turn.words, "Read my last message.")
    }
}
