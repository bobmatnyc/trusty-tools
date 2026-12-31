import Foundation
import Testing
@testable import VoiceMacCore

@MainActor struct DictationControllerTests {
    let rig = Rig()

    @Test func theShortcutRecordsAndInsertsExactlyOnce() async {
        await rig.record()
        #expect(rig.app.phase == .recording)
        #expect(rig.microphone.isOpen)
        // Three quick presses are one stop.
        for _ in 0..<3 { rig.keys.press(13, .option) }
        await rig.app.settle()
        #expect(rig.mac.fields[1]?.text == "secret words")
        #expect(rig.mac.presses == 1)
        #expect(rig.app.phase == .idle)
        #expect(!rig.microphone.isOpen)
        #expect(rig.mac.hasOldClipboard)
    }

    @Test func aPressWhileTheTextGoesInDoesNothing() async {
        await rig.record()
        rig.mac.whenPressed = { [rig] in rig.keys.press(13, .option) }
        await rig.optionW()
        #expect(rig.mac.presses == 1)
        #expect(rig.microphone.starts == 1)
    }

    @Test func escapeDiscardsSoundAndText() async {
        await rig.record()
        await rig.escape()
        #expect(rig.app.phase == .idle)
        #expect(!rig.microphone.isOpen)
        #expect(rig.transcriber.cancels > 0)
        #expect(rig.mac.presses == 0)
        #expect(rig.app.lastText == nil)
        #expect(rig.mac.hasOldClipboard)
    }

    @Test func escapeBelongsToOtherAppsExceptWhileRecording() async {
        #expect(!rig.keys.press(53))
        await rig.record()
        #expect(rig.keys.keys[.cancel] != nil)
        await rig.optionW()
        #expect(!rig.keys.press(53))
    }

    @Test func cancelWorksWhileRecognitionHangs() async {
        rig.transcriber.hangs = true
        await rig.record()
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isFinishing }
        rig.app.cancel()
        await rig.app.settle()
        #expect(rig.app.phase == .idle)
        #expect(rig.mac.presses == 0)
    }

    @Test func cancelDuringTheStartClosesTheMicrophone() async {
        rig.keys.press(13, .option)
        rig.app.cancel()
        await rig.app.settle()
        #expect(rig.app.phase == .idle)
        #expect(!rig.microphone.isOpen)
        await rig.record()
        #expect(rig.app.phase == .recording)
    }

    @Test func cancelClosesTheMicrophoneWhileTheStartHangs() async {
        rig.transcriber.beginHangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isBeginning }
        #expect(rig.microphone.isOpen)
        rig.app.cancel()
        await rig.wait { !rig.microphone.isOpen }
        #expect(!rig.microphone.isOpen)
        // The next start does not wait for the one that hangs, and that one changes nothing later.
        rig.transcriber.beginHangs = false
        rig.keys.press(13, .option)
        await rig.wait { rig.app.phase == .recording }
        #expect(rig.app.phase == .recording)
        rig.transcriber.releaseBegin()
        await rig.letOthersRun()
        #expect(rig.app.phase == .recording)
        #expect(rig.microphone.isOpen)
    }

    @Test func aSlowCancelDoesNotEndANewerRecording() async {
        await rig.record()
        rig.microphone.nextStopHangs = true
        rig.app.cancel()
        await rig.wait { rig.microphone.isStopping }
        rig.app.toggle()
        rig.app.cancel()
        rig.app.toggle()
        await rig.wait { rig.app.phase == .recording }
        #expect(rig.transcriber.active == 2)
        rig.microphone.releaseStop()
        await rig.letOthersRun()
        #expect(rig.app.phase == .recording)
        #expect(rig.microphone.isOpen)
        #expect(rig.transcriber.active == 2)
        #expect(rig.transcriber.cancelled == [1])
    }

    @Test(arguments: [2, nil]) func textStaysInThePaneAfterTheFocusMoved(to field: Int?) async {
        await rig.record()
        rig.mac.focused = field
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved))
        #expect(rig.mac.presses == 0)
        #expect(rig.mac.hasOldClipboard)
    }

    @Test func heldTextIsKeptUntilItIsCopied() async {
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        // The Start button and the menu; the shortcut is in `NewRecordingTests`.
        rig.app.toggle()
        await rig.app.settle()
        #expect(rig.app.isBlockedByHeldText)
        #expect(!rig.app.prepareToQuit())
        #expect(rig.microphone.starts == 1)
        rig.app.copyHeldText()
        #expect(rig.mac.clipboardText == "secret words")
        #expect(rig.mac.transient == ["secret words"])
        #expect(rig.app.phase == .held("secret words", .focusMoved) && !rig.app.isBlockedByHeldText, "it can be copied again")
        #expect(rig.app.prepareToQuit())
    }

    @Test func aHiddenFieldIsFoundAfterAsking() async {
        rig.mac.focused = nil
        rig.mac.hidden = 2
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.fields[2]?.text == "secret words")
    }

    /// Chromium waits two seconds before it shows its fields, and then needs time to build them.
    @Test func aFieldThatAppearsAfterTwoSecondsIsFound() async {
        rig.mac.focused = nil
        rig.mac.hidden = 2
        rig.mac.looksUntilShown = 60
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.fields[2]?.text == "secret words")
        #expect(rig.mac.presses == 1)
    }

    @Test func theMicrophoneQuestionComesOnlyAtTheFirstRecording() async {
        rig.permissions.microphone = .notAsked
        #expect(rig.permissions.asked == 0)
        await rig.record()
        #expect(rig.permissions.asked == 1)
        #expect(rig.app.phase == .notice(.microphoneReady))
        await rig.record()
        #expect(rig.app.phase == .recording)
        #expect(rig.permissions.asked == 1)
    }

    @Test func aDeniedMicrophoneIsSaid() async {
        rig.permissions.microphone = .denied
        await rig.record()
        #expect(rig.app.phase == .notice(.microphoneMissing))
        #expect(rig.microphone.starts == 0)
    }

    @Test func failuresAreSaid() async {
        rig.transcriber.state = .unsupported
        await rig.record()
        #expect(rig.app.phase == .notice(.languageUnsupported))
        rig.transcriber.state = .ready
        rig.transcriber.beginFails = true
        await rig.record()
        #expect(rig.app.phase == .notice(.recognitionFailed))
        #expect(!rig.microphone.isOpen)
        rig.microphone.fails = true
        await rig.record()
        #expect(rig.app.phase == .notice(.microphoneFailed))
    }

    @Test func aLostMicrophoneKeepsTheTextWithoutInsertingIt() async {
        await rig.record()
        rig.microphone.broke?()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly))
        #expect(rig.mac.presses == 0)
    }

    @Test func sleepOrLockClosesTheMicrophoneAndKeepsTheText() async {
        await rig.record()
        rig.app.interrupt()
        await rig.app.settle()
        #expect(!rig.microphone.isOpen)
        #expect(rig.app.phase == .held("secret words", .stoppedEarly))
        #expect(rig.mac.presses == 0)
    }

    @Test func sleepOrLockDuringTheStartEndsIt() async {
        rig.keys.press(13, .option)
        rig.app.interrupt()
        await rig.app.settle()
        #expect(rig.app.phase == .idle)
        #expect(!rig.microphone.isOpen)
    }

    @Test func sleepOrLockAfterStopKeepsTheTextToo() async {
        await rig.record()
        rig.keys.press(13, .option)
        rig.app.interrupt()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly))
        #expect(rig.mac.presses == 0)
    }

    /// The app in front gives no answer, and the text waits for one. The key press must not come after the lock.
    @Test func sleepOrLockWhileTheFieldIsAskedAgainKeepsTheText() async {
        await rig.record()
        rig.mac.emptyLooks = 5
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        await rig.wait { rig.pauses.isWaiting }
        rig.app.interrupt()
        rig.mac.emptyLooks = 0
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly))
        #expect(rig.mac.presses == 0)
        #expect(rig.mac.hasOldClipboard)
    }

    /// `isLast`: our text is on the clipboard already, and the old content must be back before the app is gone.
    @Test(arguments: [false, true]) func aQuitWhileTheFieldIsAskedAgainPastesNothing(isLast: Bool) async {
        await rig.record()
        if isLast { rig.mac.whenWritten = { [rig] in rig.mac.emptyLooks = 5 } } else { rig.mac.emptyLooks = 5 }
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.mac.transient == (isLast ? ["secret words"] : []))
        #expect(rig.app.prepareToQuit(confirmed: .dictation))
        #expect(rig.mac.hasOldClipboard)
        rig.mac.emptyLooks = 0
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.mac.presses == 0)
        #expect(rig.mac.hasOldClipboard)
    }

    @Test func aPressAndEscapeWhileTheFieldIsAskedAgainChangeNothing() async {
        await rig.record()
        rig.mac.emptyLooks = 5
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        await rig.wait { rig.pauses.isWaiting }
        rig.keys.press(13, .option)
        #expect(!rig.keys.press(53), "Esc belongs to the app in front")
        rig.app.cancel()
        #expect(rig.app.phase == .inserting)
        rig.mac.emptyLooks = 0
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .idle)
        #expect(rig.mac.fields[1]?.text == "secret words")
        #expect(rig.mac.presses == 1)
        #expect(rig.microphone.starts == 1)
        #expect(rig.log.events == [.started, .stopped, .ignoredPress(.inserting), .inserted])
    }

    @Test func accessibilitySwitchedOnIsNoticed() {
        rig.permissions.accessibility = false
        rig.app.refreshPermissions()
        #expect(rig.app.isAccessibilityMissing)
        rig.permissions.accessibility = true
        rig.app.refreshPermissions()
        #expect(!rig.app.isAccessibilityMissing)
    }

    @Test func incompleteTextIsNotInserted() async {
        rig.transcriber.transcript = Transcript(text: "half", isComplete: false)
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("half", .stoppedEarly))
        #expect(rig.mac.presses == 0)
    }

    @Test func silenceInsertsNothing() async {
        rig.transcriber.transcript = Transcript(text: " \n", isComplete: true)
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .notice(.nothingHeard))
        #expect(rig.mac.presses == 0)
        #expect(rig.mac.changeCount == 5)
    }

    @Test func levelsOfAnOldRecordingAreIgnored() async {
        await rig.record()
        rig.microphone.levels?([SoundFrame(level: 0.5)])
        #expect(rig.app.scope.picture.frames == [SoundFrame(level: 0.5)])
        let old = rig.microphone.levels
        await rig.escape()
        await rig.record()
        old?([SoundFrame(level: 0.9)])
        #expect(rig.app.scope.picture.frames.isEmpty)
    }

    @Test func levelsCarryTheTimeOfTheirArrival() async {
        await rig.record()
        let start = Date.now
        rig.microphone.levels?([SoundFrame(level: 0.5)])
        #expect(rig.app.scope.picture.arrival >= start && rig.app.scope.picture.arrival <= .now)
    }

    /// `LogEvent` has no string; this also covers what a later case could add.
    @Test func theLogHoldsNoDictatedWords() async {
        await rig.record()
        await rig.optionW()
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.log.events == [.started, .stopped, .inserted, .started, .stopped, .held(.focusMoved)])
        #expect(!String(describing: rig.log.events).contains("secret"))
    }

    @Test func theLogNamesEachIgnoredPress() async {
        rig.keys.press(13, .option)
        rig.keys.press(13, .option)
        await rig.app.settle()
        rig.mac.whenPressed = { [rig] in rig.keys.press(13, .option) }
        rig.keys.press(13, .option)
        rig.keys.press(13, .option)
        await rig.app.settle()
        #expect(rig.log.events == [.ignoredPress(.starting), .started, .stopped, .ignoredPress(.writing),
                                   .ignoredPress(.inserting), .inserted])
        rig.log.events = []
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        rig.app.clearHistory()
        await rig.optionW()
        #expect(rig.log.events == [.started, .stopped, .held(.focusMoved), .ignoredPress(.textKept)])
    }

    @Test func theLogNamesAPressWhileTheEngineIsPrepared() async {
        rig.transcriber.state = .needsPreparing
        rig.transcriber.prepareHangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.app.phase == .preparing }
        rig.keys.press(13, .option)
        #expect(rig.log.events == [.ignoredPress(.preparing)])
        rig.transcriber.releaseModel()
        await rig.app.settle()
    }

    @Test func everyReasonSaysWhereTheTextIs() {
        let reasons: [Reason] = [.accessibilityMissing, .noField, .focusMoved, .secureField, .clipboardUnreadable,
                                 .pasteFailed, .unconfirmed, .stoppedEarly, .tooLong, .uncertain, .tooQuiet, .noPause]
        for reason in reasons { #expect(reason.line.contains("copy")) }
    }
}
