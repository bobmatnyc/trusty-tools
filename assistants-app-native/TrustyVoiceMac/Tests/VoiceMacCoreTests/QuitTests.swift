import Testing
@testable import VoiceMacCore

/// No way to quit loses words without a question.
@MainActor struct QuitTests {
    @MainActor private final class Ends { var all: [TesterEnd] = [] }
    let rig = Rig()

    @Test func anIdleAppQuitsWithoutAQuestion() {
        #expect(rig.app.quitQuestion == nil && rig.app.prepareToQuit())
    }

    @Test func aRecordingIsNotCutOffWithoutAYes() async {
        await rig.record()
        #expect(rig.app.quitQuestion == .dictation && !rig.app.prepareToQuit())
        #expect(rig.app.phase == .recording && rig.microphone.isOpen, "nothing changes before the answer")
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
        await rig.record()
        #expect(rig.app.prepareToQuit(isConfirmed: true))
        await rig.app.settle()
        #expect(!rig.microphone.isOpen)
    }

    @Test func theWritingAndTheInsertionAskToo() async {
        await rig.record()
        rig.transcriber.hangs = true
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isFinishing }
        #expect(rig.app.phase == .transcribing && rig.app.quitQuestion == .dictation && !rig.app.prepareToQuit())
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.phase == .inserting && rig.app.quitQuestion == .dictation && !rig.app.prepareToQuit())
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.mac.fields[1]?.text == "secret words" && rig.app.prepareToQuit())
    }

    /// The question can stay so long that the text is kept meanwhile. The yes was not about that.
    @Test func aYesDoesNotLoseATextThatWasKeptMeanwhile() async {
        await rig.record()
        #expect(rig.app.quitQuestion == .dictation)
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved) && rig.app.quitQuestion == nil)
        #expect(!rig.app.prepareToQuit(isConfirmed: true) && rig.app.isBlockedByHeldText)
    }

    @Test func aMeetingIsAskedAboutAndAConversationIsNot() {
        let ends = Ends()
        #expect(rig.app.desk.take(.meeting) { ends.all.append($0) } == true)
        #expect(rig.app.quitQuestion == .meeting && !rig.app.prepareToQuit() && ends.all.isEmpty)
        #expect(rig.app.prepareToQuit(isConfirmed: true) && ends.all == [.quit])
        rig.app.desk.giveBack(.meeting)
        #expect(rig.app.desk.take(.conversation) { _ in } == true)
        #expect(rig.app.quitQuestion == nil)
    }

    @Test func theQuestionsSayWhatIsLost() {
        #expect(QuitQuestion.dictation.line.contains("lost") && QuitQuestion.meeting.line.contains("kept"))
        #expect(QuitQuestion.dictation.keep == "Keep Dictating" && QuitQuestion.meeting.keep == "Keep Recording")
    }
}
