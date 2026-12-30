import Foundation
import Testing
@testable import VoiceMacCore

/// From the end of a recording to the paste: the lines turn without a break, and without a paste they go at once.
@MainActor struct PasteAfterStopTests {
    let rig = Rig()

    /// Records, stops, and returns while the engine still writes.
    private func stopAndWrite() async {
        await rig.record()
        rig.transcriber.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isFinishing }
    }

    private func finishWriting() async {
        rig.transcriber.releaseFinish()
        await rig.app.settle()
    }

    private var hasNoLines: Bool { rig.app.pasteRoll == nil && rig.app.band == .idle && rig.app.calmBand == .idle }

    /// Asked in the same moment as the key press, before anything else can run or be drawn.
    @Test func theFirstPictureAfterTheStopHasTheWholeTube() async throws {
        await rig.record()
        #expect(rig.app.band == .recording && rig.app.pasteRoll == nil)
        rig.keys.press(13, .option)
        let roll = try #require(rig.app.pasteRoll)
        #expect(rig.app.phase == .transcribing && rig.app.band == .rolling(roll))
        let lines = PasteLines.lines(at: Date.now.timeIntervalSince(roll.began))
        #expect(lines.filter { $0.opacity > 0.1 }.count >= 5 && (lines.map(\.opacity).max() ?? 0) > 0.9, "not faint, not empty")
        await rig.app.settle()
    }

    /// An app that hangs can keep each question for half a second. The lines and the end of the capture do not wait for it.
    @Test func anAppThatHangsHoldsNeitherTheLinesNorTheCapture() async {
        await rig.record()
        rig.mac.hangs = true
        rig.keys.press(13, .option)
        #expect(rig.app.band != .idle && rig.app.band != .recording && rig.app.phase == .transcribing)
        await rig.wait { rig.mac.isAsked && !rig.microphone.isOpen }
        #expect(rig.mac.isAsked && !rig.microphone.isOpen)
        await rig.letOthersRun()
        #expect(rig.app.phase == .transcribing && rig.app.statusWord == "Writing" && rig.mac.presses == 0, "nothing goes in before the answer")
        rig.mac.answer()
        await rig.app.settle()
        #expect(rig.app.phase == .idle && rig.mac.fields[1]?.text == "secret words")
        #expect(rig.app.history.entries.isEmpty, "a late answer is no answer")
    }

    /// The question is about the moment of the stop, and a late look does not know that moment.
    @Test func aPasswordFieldAtTheStopCountsAlsoWithALateAnswer() async {
        await rig.record()
        rig.mac.hangs = true
        rig.mac.fields[1]?.isSecure = true
        rig.keys.press(13, .option)
        rig.mac.fields[1]?.isSecure = false
        await rig.wait { rig.mac.isAsked }
        rig.mac.answer()
        await rig.app.settle()
        #expect(rig.app.history.entries.isEmpty)
    }

    /// Protection of the keyboard is known at once, without a question.
    @Test func aProtectedKeyboardAtTheStopCountsToo() async {
        await rig.record()
        rig.mac.isKeyboardProtected = true
        rig.keys.press(13, .option)
        rig.mac.isKeyboardProtected = false
        await rig.app.settle()
        #expect(rig.app.history.entries.isEmpty)
    }

    /// The target is the field of the start; a click right after the stop does not change that.
    @Test func theFieldOfTheStartStaysTheTargetWhileAnAppHangs() async {
        await rig.record()
        rig.mac.hangs = true
        rig.keys.press(13, .option)
        rig.mac.focused = 2
        await rig.wait { rig.mac.isAsked }
        rig.mac.answer()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .focusMoved) && rig.mac.presses == 0)
    }

    /// An hourglass stays only before a recording.
    @Test func noHourglassAfterTheStop() async {
        rig.transcriber.beginHangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isBeginning }
        #expect(rig.app.mainButton == .busy && rig.app.busySymbol == "hourglass")
        rig.transcriber.beginHangs = false
        rig.transcriber.releaseBegin()
        await rig.app.settle()
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        #expect(rig.app.phase == .transcribing && rig.app.mainButton == .busy && rig.app.busySymbol == "mic.fill")
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.phase == .inserting && rig.app.mainButton == .busy && rig.app.busySymbol == "mic.fill")
        rig.pauses.release()
        await rig.app.settle()
    }

    /// Through the writing, the look at the field, the paste and the last lines: one start, so no jump.
    @Test func aSlowWritingAndItsPasteAreOneTurn() async throws {
        await stopAndWrite()
        let began = try #require(rig.app.pasteRoll?.began)
        await rig.letOthersRun()
        #expect(rig.app.pasteRoll == PasteRoll(began: began) && rig.app.statusWord == "Writing" && !rig.app.isPasting)
        rig.pauses.isHeld = true
        // One for the look before the insertion, one for the insertion.
        rig.mac.emptyLooks = 2
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.phase == .inserting && rig.app.pasteRoll == PasteRoll(began: began) && rig.app.statusWord == "Writing")
        // To the wait for the text after the key press.
        await step()
        #expect(rig.app.pasteRoll == PasteRoll(began: began, isPaste: true) && rig.app.statusWord == "Pasting")
        await step()
        await step()
        #expect(rig.app.phase == .idle && rig.app.pasteRoll?.began == began && rig.app.pasteRoll?.ended != nil)
        rig.pauses.release()
        await rig.app.settle()
        #expect(hasNoLines)
    }

    private func step() async {
        rig.pauses.release()
        rig.pauses.isHeld = true
        await rig.wait { rig.pauses.isWaiting }
    }

    @Test func aFastPasteKeepsTheStartOfTheStop() async throws {
        await rig.record()
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        let began = try #require(rig.app.pasteRoll?.began)
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.pasteRoll == PasteRoll(began: began, isPaste: true))
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .idle && hasNoLines)
    }

    /// Angle, height, strength and thickness: the key press changes only the words.
    @Test(arguments: [0.4, 1, 7.3]) func thePasteGoesOnInTheTurnOfTheWriting(seconds: Double) async throws {
        await stopAndWrite()
        let writing = try #require(rig.app.pasteRoll)
        rig.pauses.isHeld = true
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        let pasting = try #require(rig.app.pasteRoll), moment = writing.began.addingTimeInterval(seconds)
        #expect(!writing.isPaste && pasting.isPaste)
        let old = writing.lines(at: moment), new = pasting.lines(at: moment.addingTimeInterval(1.0 / 60))
        #expect(pasting.lines(at: moment) == old)
        func angle(_ line: PasteLines.Line) -> Double { acos(1 - 2 * line.height) * 180 / .pi }
        for line in new {
            guard let before = old.first(where: { $0.id == line.id }) else {
                #expect(line.opacity < 0.1, "a new line comes at the lower edge")
                continue
            }
            #expect(abs(angle(line) - angle(before) - 2.5) < 1e-3, "150 degrees a second")
            #expect(abs(line.opacity - before.opacity) < 0.2 && abs(line.width - before.width) < 0.03)
        }
        for line in old where !new.contains(where: { $0.id == line.id }) { #expect(line.opacity < 0.1) }
        rig.pauses.release()
        await rig.app.settle()
    }

    /// The tube of a minute turns as in its first second.
    @Test(arguments: [0.1, 1, 60]) func theTubeDoesNotJumpHoweverLongItTurns(start: Double) {
        for step in 0..<240 {
            let time = start + Double(step) / 60
            let old = PasteLines.lines(at: time), new = PasteLines.lines(at: time + 1.0 / 60)
            #expect(old.filter { $0.opacity > 0.1 }.count >= 8)
            for line in new {
                guard let before = old.first(where: { $0.id == line.id }) else { continue }
                // 2.5 degrees of the turn; at the front that is the most, 0.0218 of the band.
                #expect(line.height > before.height && line.height - before.height < 0.022)
            }
        }
    }

    /// The engine is not sure, so the text is kept.
    @Test func aWithheldTextEndsTheLinesAtOnce() async {
        rig.transcriber.transcript = Transcript(text: "secret words", isComplete: true, isUncertain: true)
        await stopAndWrite()
        #expect(rig.app.band != .idle)
        await finishWriting()
        #expect(rig.app.phase == .held("secret words", .uncertain) && rig.app.statusWord == "Text kept")
        #expect(hasNoLines && rig.app.pasteEnd == nil && rig.mac.presses == 0)
    }

    @Test(arguments: [true, false]) func nothingHeardOrAnErrorEndsThemAtOnce(isComplete: Bool) async {
        rig.transcriber.transcript = Transcript(text: "", isComplete: isComplete)
        await stopAndWrite()
        #expect(rig.app.band != .idle)
        await finishWriting()
        #expect(rig.app.phase == .notice(isComplete ? .nothingHeard : .recognitionFailed) && rig.app.statusWord == "Message")
        #expect(hasNoLines && rig.app.pasteEnd == nil)
    }

    @Test func aCancelEndsThemInTheSameMoment() async {
        await stopAndWrite()
        #expect(rig.app.band != .idle)
        rig.app.cancel()
        #expect(rig.app.phase == .idle && hasNoLines && rig.app.statusWord == "Ready")
        await rig.app.settle()
        #expect(hasNoLines && rig.mac.presses == 0)
    }

    @Test func withoutAnEngineThereAreNone() async {
        rig.transcriber.state = .needsDownload(bytes: nil)
        rig.keys.press(13, .option)
        #expect(hasNoLines)
        await rig.app.settle()
        #expect(rig.app.phase == .notice(.notReady) && hasNoLines)
    }

    /// During the writing a cancel comes first, as before; after the paste nothing does.
    @Test(arguments: [true, false]) func aNewRecordingShowsItsWaveAtOnce(isCancelled: Bool) async {
        if isCancelled {
            await stopAndWrite()
            rig.app.cancel()
            rig.transcriber.hangs = false
        } else {
            await rig.record()
            rig.pauses.isHeld = true
            rig.keys.press(13, .option)
            await rig.wait { rig.pauses.isWaiting }
            await step()
            await step()
            #expect(rig.app.phase == .idle && rig.app.pasteRoll?.ended != nil)
        }
        rig.keys.press(13, .option)
        #expect(rig.app.phase == .starting && hasNoLines)
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .recording && rig.app.band == .recording && rig.app.calmBand == .recording)
    }

    /// The still form from the stop on, and no last lines.
    @Test func reduceMotionShowsTheStillLinesFromTheStopOn() async {
        await stopAndWrite()
        #expect(rig.app.calmBand == rig.app.band && rig.app.calmBand != .idle)
        rig.pauses.isHeld = true
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.isPasting && rig.app.calmBand == rig.app.band)
        await step()
        await step()
        #expect(rig.app.pasteRoll?.ended != nil && rig.app.calmBand == .idle)
        rig.pauses.release()
        await rig.app.settle()
    }

    /// VoiceOver hears "Pasting" once, for a real paste; until then the lines are called "Writing".
    @Test func theWordsStayTrue() async {
        #expect(PasteRoll(began: .now).label == "Writing")
        #expect(PasteRoll(began: .now, isPaste: true).label == "Pasting")
        #expect(PasteRoll(began: .now, isPaste: true, ended: .now).label == "Not recording.")
        await stopAndWrite()
        #expect(rig.app.pasteRoll?.label == "Writing" && !rig.app.announcesPaste(isRound: true))
        rig.pauses.isHeld = true
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.pasteRoll?.label == "Pasting" && rig.app.announcesPaste(isRound: true))
        rig.pauses.release()
        await rig.app.settle()
    }

    @Test func theReadyCueWaitsForTheLastLines() async {
        await stopAndWrite()
        #expect(!rig.app.wantsReadyCue)
        rig.pauses.isHeld = true
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        await step()
        await step()
        #expect(rig.app.phase == .idle && rig.app.pasteRoll != nil && !rig.app.wantsReadyCue)
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.wantsReadyCue)
    }
}
