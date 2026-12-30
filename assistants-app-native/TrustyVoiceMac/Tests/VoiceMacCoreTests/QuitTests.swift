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
        #expect(rig.app.prepareToQuit(confirmed: .dictation))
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
        #expect(!rig.app.prepareToQuit(confirmed: .dictation) && rig.app.isBlockedByHeldText)
    }

    @Test func aMeetingIsAskedAboutAndAConversationIsNot() {
        let ends = Ends()
        #expect(rig.app.desk.take(.meeting) { ends.all.append($0) } == true)
        #expect(rig.app.quitQuestion == .meeting && !rig.app.prepareToQuit() && ends.all.isEmpty)
        #expect(rig.app.prepareToQuit(confirmed: .meeting) && ends.all == [.quit])
        rig.app.desk.giveBack(.meeting)
        #expect(rig.app.desk.take(.conversation) { _ in } == true)
        #expect(rig.app.quitQuestion == nil)
    }

    /// Two minutes of sound were gone after Quit by mistake and Esc for "no".
    @Test func escapeCancelsNothingWhileTheQuestionIsThere() async {
        await rig.record()
        rig.app.shownQuitQuestion = .dictation
        #expect(!rig.keys.press(53), "the key belongs to the question")
        rig.app.cancel()
        await rig.app.settle()
        #expect(rig.app.phase == .recording && rig.microphone.isOpen)
        rig.app.shownQuitQuestion = nil
        #expect(rig.app.phase == .recording)
        await rig.escape()
        #expect(rig.app.phase == .idle && !rig.microphone.isOpen, "as before")
    }

    @Test func aRecordingThatOpensUnderTheQuestionGetsItsEscapeAfterwards() async {
        rig.keys.press(13, .option)
        #expect(rig.app.phase == .starting && rig.app.quitQuestion == .dictation && !rig.app.prepareToQuit())
        rig.app.shownQuitQuestion = .dictation
        await rig.app.settle()
        #expect(rig.app.phase == .recording && !rig.keys.press(53))
        rig.app.shownQuitQuestion = nil
        await rig.escape()
        #expect(rig.app.phase == .idle)
    }

    @Test func theShortcutTheButtonsAndASecondQuitChangeNothingMeanwhile() async {
        await rig.record()
        rig.app.shownQuitQuestion = .dictation
        await rig.optionW()
        rig.app.toggle()
        await rig.app.settle()
        #expect(rig.app.phase == .recording && rig.microphone.isOpen && rig.log.events.last == .ignoredPress(.quitQuestion))
        #expect(!rig.app.prepareToQuit() && !rig.app.prepareToQuit(confirmed: .dictation) && rig.app.phase == .recording)
        rig.app.shownQuitQuestion = nil
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
    }

    @Test func aMeetingStaysAndNoDictationStartsMeanwhile() async {
        let ends = Ends()
        #expect(rig.app.desk.take(.meeting) { ends.all.append($0) } == true)
        rig.app.shownQuitQuestion = .meeting
        await rig.optionW()
        rig.app.switchView(to: .mini)
        #expect(ends.all.isEmpty)
        rig.app.desk.giveBack(.meeting)
        await rig.optionW()
        #expect(rig.app.phase == .idle)
    }

    @Test func aYesAboutAMeetingIsNoneAboutADictation() async {
        #expect(rig.app.desk.take(.meeting) { _ in } == true)
        #expect(rig.app.quitQuestion == .meeting)
        rig.app.desk.giveBack(.meeting)
        await rig.record()
        #expect(!rig.app.prepareToQuit(confirmed: .meeting) && rig.app.phase == .recording && rig.microphone.isOpen)
        #expect(rig.app.quitQuestion == .dictation, "so it is asked about too")
    }

    @Test func aLockStillEndsTheRecordingAndKeepsItsText() async {
        await rig.record()
        rig.app.shownQuitQuestion = .dictation
        rig.app.interrupt()
        await rig.app.settle()
        #expect(!rig.microphone.isOpen && rig.app.quitQuestion == nil)
        rig.app.shownQuitQuestion = nil
        #expect(!rig.app.prepareToQuit(confirmed: .dictation), "the text is kept")
    }

    @Test(arguments: [UInt16(53), 36, 76]) func aKeyKeepsTheWorkWhenItComesUp(key: UInt16) {
        var keys = QuitQuestionKeys()
        #expect(keys.take(key, isDown: true, isRepeat: true) == .taken, "it was down before the question")
        #expect(keys.take(key, isDown: false, isRepeat: false) == .taken)
        #expect(keys.take(key, isDown: true, isRepeat: false) == .taken)
        #expect(keys.take(key, isDown: true, isRepeat: true) == .taken)
        #expect(keys.take(key, isDown: false, isRepeat: false) == .keep)
        #expect(keys.take(49, isDown: true, isRepeat: false) == .other, "Tab and Space choose a button as ever")
    }

    @Test func theQuestionsSayWhatIsLost() {
        #expect(QuitQuestion.dictation.line.contains("lost") && QuitQuestion.meeting.line.contains("kept"))
        #expect(QuitQuestion.dictation.keep == "Keep Dictating" && QuitQuestion.meeting.keep == "Keep Recording")
    }
}
