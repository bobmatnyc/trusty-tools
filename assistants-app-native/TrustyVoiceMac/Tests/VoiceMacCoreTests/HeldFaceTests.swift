import AppKit
import Foundation
import LocalSpeech
import Testing
@testable import VoiceMacCore

/// A kept text in Mini: what `HeldFace` draws in each case, and when its buttons take a click.
@MainActor struct HeldFaceTests {
    let rig = Rig()

    private func say(_ doubts: Set<Doubt> = [], isComplete: Bool = true, isTooLong: Bool = false) {
        rig.transcriber.transcript = Transcript(text: "sample words", isComplete: isComplete, isTooLong: isTooLong, isUncertain: !doubts.isEmpty,
                                                mayMissWords: doubts.contains(.noPause), doubts: doubts)
    }

    private func dictate(endIn field: Int? = 1) async {
        await rig.record()
        rig.mac.focused = field
        await rig.optionW()
    }

    /// With the text and all three buttons, and with no window beside Mini.
    private func expectWhole(_ title: String, _ first: String, _ second: String) {
        #expect(rig.app.heldWords == HeldWords(title: title, lines: [first, second], text: "sample words", missingInsert: nil))
        #expect(rig.app.canInsertHeldText && rig.app.isMiniVisible && !rig.app.isDetailVisible && !rig.app.needsHeldNotice)
        #expect(rig.app.pasteRoll == nil && rig.app.isFaceOpen)
    }

    @Test(arguments: [
        ([.quietRecording], "Too quiet", "The sound was very quiet."), ([.roundBrackets], "Not inserted", "Some words were unclear."),
        ([.noPause], "Not inserted", "Words may be missing.")
    ] as [(Set<Doubt>, String, String)])
    func aDoubtfulTextNamesTheDoubt(doubts: Set<Doubt>, title: String, line: String) async {
        say(doubts)
        await dictate()
        expectWhole(title, line, "Check the text, then Insert.")
    }

    @Test(arguments: [false, true]) func aRecordingThatEndedByItselfSaysSo(isTooLong: Bool) async {
        say(isComplete: false, isTooLong: isTooLong)
        await dictate()
        expectWhole("Not inserted", isTooLong ? "It ended after 60 minutes." : "The recording ended early.", "Check the text, then Insert.")
    }

    @Test func aMissingFieldAndAnotherPlaceSayWhereToClick() async {
        say()
        await dictate(endIn: 2)
        expectWhole("Not inserted", "You moved to another place.", "Click your field, then Insert.")
        rig.app.dismiss()
        #expect(rig.app.heldWords == nil && !rig.app.isFaceOpen, "it folds after Discard")
        rig.mac.focused = nil
        await dictate(endIn: nil)
        expectWhole("Not inserted", "No text field found.", "Click one, then Insert.")
    }

    @Test func aTextThatMayHaveArrivedHasNoInsertAndSaysWhy() async {
        say()
        rig.mac.ignoresPaste = true
        await dictate()
        #expect(rig.app.heldWords == HeldWords(title: "May have arrived", lines: ["Look at the field first.", "No Insert: it may be there."],
                                               text: "sample words", missingInsert: .mayHaveArrived))
        #expect(rig.app.heldAnnouncement?.contains("There is no Insert, because the text may have arrived already.") == true)
    }

    /// Nothing of the text gets to the view, so neither the eye nor VoiceOver finds it.
    @Test(arguments: [false, true]) func nearAPasswordFieldTheTextIsHidden(isUnknown: Bool) async throws {
        say([.quietRecording])
        if isUnknown { rig.mac.checkFails = true } else { rig.mac.fields[1]?.isSecure = true }
        await dictate()
        let words = try #require(rig.app.heldWords)
        #expect(words.text == nil && words.missingInsert == .hidden && !rig.app.canInsertHeldText)
        #expect(words.lines == ["The sound was very quiet.", "No Insert: the text is hidden."])
        #expect(!"\(words)".contains("sample") && rig.app.heldAnnouncement?.contains("sample") == false)
        rig.app.copyHeldText()
        #expect(rig.mac.clipboardText == "sample words" && rig.app.heldWords == nil)
    }

    @Test func aPasswordFieldThatComesLaterHidesItInMini() async {
        say()
        await dictate(endIn: 2)
        rig.mac.fields[2]?.isSecure = true
        rig.app.lookForPasswordField()
        rig.mac.fields[2]?.isSecure = false
        #expect(rig.app.heldWords?.text == nil && rig.app.heldWords?.lines.last == "No Insert: the text is hidden.")
    }

    /// The lines of the paste come in the same place, and then Mini folds.
    @Test func insertShowsThePasteAndFolds() async {
        say()
        await dictate(endIn: 2)
        rig.pauses.isHeld = true
        rig.app.insertHeldText()
        await rig.wait { rig.pauses.isWaiting && rig.app.isPasting }
        #expect(rig.app.heldWords == nil && rig.app.isFaceOpen && rig.app.isPasting && !rig.app.isDetailVisible)
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.mac.fields[2]?.text == "sample words" && rig.mac.presses == 1 && !rig.app.isFaceOpen)
    }

    @Test func aFailedInsertBringsTheControlsBack() async {
        say()
        await dictate(endIn: 2)
        let signal = rig.app.heldSignals
        rig.mac.focused = nil
        rig.app.insertHeldText()
        await rig.app.settle()
        expectWhole("Not inserted", "No text field found.", "Click one, then Insert.")
        #expect(rig.app.heldSignals == signal + 1, "the buttons wait again")
    }

    /// A text that is not in the list, a refused Quit, and the close button of Mini.
    @Test func aTextThatHasToWaitStaysAndSaysSo() async {
        say()
        await dictate(endIn: 2)
        rig.app.clearHistory()
        await rig.optionW()
        #expect(rig.app.heldWords?.lines == ["This text waits first.", "Insert, copy or discard it."] && rig.microphone.starts == 1)
        #expect(!rig.app.prepareToQuit() && rig.app.heldWords?.text == "sample words")
        rig.app.closeView()
        #expect(rig.app.heldWords?.text == "sample words" && rig.app.isMiniVisible)
        rig.app.interrupt()
        #expect(rig.app.phase == .held("sample words", .focusMoved), "a lock or the sleep takes nothing")
        rig.app.dismiss()
        #expect(!rig.app.isMiniVisible, "the user had closed it")
    }

    @Test func aNewDictationTakesThePlaceAndTheListKeepsTheOldText() async {
        say()
        await dictate(endIn: 2)
        await rig.optionW()
        #expect(rig.app.phase == .recording && rig.app.heldWords == nil && rig.app.hasEarlierText)
        rig.transcriber.transcript = Transcript(text: "newer words", isComplete: true)
        rig.mac.focused = 1
        await rig.optionW()
        #expect(rig.app.heldWords?.text == "newer words" && rig.app.history.entries.map(\.text) == ["newer words", "sample words"])
    }

    @Test func insertWaitsWhileTheShortcutIsEdited() async {
        say()
        await dictate(endIn: 2)
        rig.app.editShortcut()
        #expect(rig.app.heldPlace == .mini && rig.app.isDetailVisible)
        #expect(rig.app.heldWords?.missingInsert == .shortcutIsEdited && rig.app.heldWords?.lines.last == "Insert waits for the shortcut.")
        rig.app.cancelDraft()
        #expect(rig.app.canInsertHeldText)
    }

    @Test func withFullOpenMiniShowsNothing() async {
        rig.app.switchView(to: .full)
        say()
        await dictate(endIn: 2)
        #expect(rig.app.heldWords == nil && rig.app.needsHeldNotice)
        rig.app.setFullAway(true)
        #expect(rig.app.heldWords?.text == "sample words" && !rig.app.needsHeldNotice)
    }

    // MARK: Clicks

    @Test func theButtonsWaitAndAnEarlyClickIsAnswered() async {
        let pauses = FakePause(), controls = HeldControls(pause: { _ in await pauses.pause() })
        #expect(!controls.isReady(1), "before the window has told of the text")
        pauses.isHeld = true
        controls.came(1, at: 100)
        #expect(!controls.isReady(1) && !controls.takes(clickAt: 100.4, 1) && controls.wasEarly)
        await rig.wait { pauses.waits == 2 }
        pauses.release()
        await rig.wait { controls.isReady(1) && !controls.wasEarly }
        #expect(controls.isReady(1) && controls.takes(clickAt: 100.5, 1) && !controls.wasEarly)
        #expect(!controls.isReady(2) && !controls.takes(clickAt: 101, 2) && controls.wasEarly, "a newer text")
        controls.gone()
        #expect(!controls.isReady(1) && !controls.wasEarly)
    }

    /// The wait of the first text must not make the buttons of the second one ready.
    @Test func aNewerTextStartsTheWaitAgain() async {
        let pauses = FakePause(), controls = HeldControls(pause: { _ in await pauses.pause() })
        pauses.isHeld = true
        controls.came(1, at: 100)
        await rig.wait { pauses.isWaiting }
        controls.came(2, at: 100.3)
        #expect(!controls.takes(clickAt: 100.6, 2))
        pauses.release()
        await rig.wait { controls.isReady(2) }
        #expect(controls.isReady(2) && !controls.isReady(1) && controls.takes(clickAt: 100.9, 2))
    }

    @Test func onlyThePlacesOfTheButtonsWait() {
        for index in 0..<3 {
            let button = FaceLayout.heldButton(index)
            #expect(FaceLayout.isOnHeldButton(CGPoint(x: button.midX, y: button.midY), hasInsert: true))
            #expect(FaceLayout.isOnHeldButton(CGPoint(x: button.midX, y: button.midY), hasInsert: false) == (index > 0))
        }
        for place in [FaceLayout.main, FaceLayout.heldText, FaceLayout.words] + (0..<FaceLayout.smallCount).map(FaceLayout.small) {
            #expect(!FaceLayout.isOnHeldButton(CGPoint(x: place.midX, y: place.midY), hasInsert: true))
        }
    }

    // MARK: Words and colours

    /// Measured with the fonts of `HeldFace`.
    @Test func allWordsFitWithoutBeingCut() {
        func width(_ text: String, _ size: CGFloat, _ weight: NSFont.Weight) -> CGFloat {
            (text as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: size, weight: weight)]).width
        }
        let missing: [MissingInsert] = [.hidden, .mayHaveArrived, .shortcutIsEdited]
        let lines = Reason.allCases.flatMap { [$0.faceLine, $0.faceStep] } + missing.map(\.faceLine)
            + ["This text waits first.", "Insert, copy or discard it.", "No Insert: copy or discard it.", HeldWords.earlyLine]
        for line in lines { #expect(width(line, 11, .medium) <= FaceLayout.heldReason.width, "\(line)") }
        // The sign and its gap have the rest.
        for reason in Reason.allCases { #expect(width(reason.faceTitle, 11, .semibold) <= FaceLayout.words.width - 18, "\(reason.faceTitle)") }
        for name in ["Insert", "Discard"] { #expect(width(name, 12, .semibold) <= FaceLayout.heldButton(0).width - 16) }
        #expect(width(HeldWords.hiddenLine, 12, .regular) <= 2 * FaceLayout.heldText.width - 40, "two lines")
    }

    /// The ratio of WCAG for two greys. The plate is solid, so neither the desktop nor Reduce Transparency changes it, and no
    /// colour here follows light and dark mode.
    @Test(arguments: [false, true]) func wordsAndButtonsAreClear(hasMoreContrast: Bool) {
        func light(_ grey: Double) -> Double { grey <= 0.04045 ? grey / 12.92 : pow((grey + 0.055) / 1.055, 2.4) }
        func contrast(_ one: Double, _ other: Double) -> Double {
            (max(light(one), light(other)) + 0.05) / (min(light(one), light(other)) + 0.05)
        }
        let plate = HeldColors.plate(hasMoreContrast: hasMoreContrast), words = hasMoreContrast ? 7.0 : 4.5
        #expect(contrast(HeldColors.word, plate) >= words && contrast(HeldColors.quiet, plate) >= words)
        for isMain in [true, false] {
            for isReady in [true, false] {
                let look = HeldColors.button(isMain: isMain, isReady: isReady, hasMoreContrast: hasMoreContrast)
                #expect(contrast(look.label, look.fill) >= words && contrast(look.edge, plate) >= 3)
            }
            #expect(HeldColors.button(isMain: isMain, isReady: true, hasMoreContrast: hasMoreContrast)
                        != HeldColors.button(isMain: isMain, isReady: false, hasMoreContrast: hasMoreContrast))
        }
    }
}
