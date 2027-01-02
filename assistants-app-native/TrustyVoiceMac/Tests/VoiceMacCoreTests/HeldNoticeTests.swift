import Foundation
import Testing
@testable import VoiceMacCore

/// A kept text: when Mini shows it and when the notice, what it says, and what its buttons do.
@MainActor struct HeldNoticeTests {
    let rig = Rig()

    /// The user goes to field 2 before the stop, so the text is kept.
    private func keepText() async {
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved))
    }

    private func full(onThisSpace: Bool = true, hasKeyboard: Bool = false, covered: Bool = false) {
        rig.app.fullIs(inDock: false, hidden: false, onThisSpace: onThisSpace, hasKeyboard: hasKeyboard, covered: covered)
    }

    /// Never two places at once, and never none.
    @Test func aKeptTextHasItsNoticeOnlyWhileFullIsOpenAndTheUserIsElsewhere() async {
        #expect(rig.app.heldPlace == nil)
        await keepText()
        #expect(rig.app.heldPlace == .mini && !rig.app.needsHeldNotice)
        rig.app.closeView()
        #expect(rig.app.heldPlace == .mini && rig.app.isMiniVisible, "a closed Mini stays while a text waits")
        rig.app.switchView(to: .full)
        full(covered: true)
        #expect(rig.app.heldPlace == .notice && rig.app.needsHeldNotice, "Full is behind another window")
        full()
        #expect(rig.app.heldPlace == .notice, "Full is seen, but the user types in another app")
        full(onThisSpace: false)
        #expect(rig.app.heldPlace == .mini, "another app fills the screen, and Mini stands in")
        full(hasKeyboard: true)
        #expect(rig.app.heldPlace == .full, "Full shows the text itself")
        full()
        rig.app.editShortcut()
        #expect(rig.app.heldPlace == .full, "the editor in Full needs the keyboard")
        rig.app.cancelDraft()
        #expect(rig.app.heldPlace == .notice)
        rig.app.dismiss()
        #expect(rig.app.heldPlace == nil && !rig.app.needsHeldNotice)
    }

    @Test func theNoticeShowsNoListAndNoEngine() async {
        rig.app.switchView(to: .full)
        rig.app.openHistory()
        full()
        #expect(rig.app.isListInPane && rig.app.isEngineInPane)
        await keepText()
        rig.app.openHistory()
        full()
        #expect(rig.app.needsHeldNotice && rig.app.isHistoryOpen && rig.app.isPaneOpen)
        #expect(!rig.app.isListInPane && !rig.app.isEngineInPane)
        rig.app.dismiss()
        #expect(rig.app.isListInPane, "the list was open before")
    }

    /// The Close button of the pane must not discard the text beside it.
    @Test func besideMiniTheListOpensAndClosesAndTheTextStays() async {
        await keepText()
        #expect(!rig.app.isDetailVisible, "no second window by itself")
        rig.app.toggleHistory()
        rig.app.toggleDetails()
        #expect(rig.app.isDetailVisible && rig.app.isListInPane && rig.app.isEngineInPane && rig.app.heldPlace == .mini)
        rig.app.closePane()
        #expect(!rig.app.isDetailVisible && rig.app.phase == .held("secret words", .focusMoved))
        rig.app.dismiss()
        rig.app.toggleHistory()
        rig.app.closePane()
        #expect(!rig.app.isDetailVisible && rig.app.phase == .idle, "as before without a text")
    }

    @Test func theNoticeSaysWhatHappenedWithoutTheText() async throws {
        await keepText()
        let words = try #require(rig.app.heldAnnouncement)
        #expect(words.hasPrefix("Your text was not inserted.") && words.contains("you moved to another field"))
        #expect(!words.contains("secret"))
        #expect(Reason.unconfirmed.title == "Your text may not have arrived")
        rig.app.dismiss()
        #expect(rig.app.heldAnnouncement == nil)
    }

    @Test func insertPutsTheTextOnceIntoTheFieldOfTheClick() async {
        await keepText()
        #expect(rig.app.canInsertHeldText && rig.mac.presses == 0)
        for _ in 0..<2 { rig.app.insertHeldText() }
        await rig.app.settle()
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.mac.fields[2]?.text == "secret words" && rig.mac.fields[1]?.text == "")
        #expect(rig.mac.presses == 1 && rig.app.phase == .idle)
        #expect(rig.mac.hasOldClipboard)
        #expect(rig.log.events.last == .inserted)
    }

    /// The user can go elsewhere before the insertion starts.
    @Test func insertTakesTheFieldOfTheClickAndNoLaterOne() async {
        await keepText()
        rig.app.insertHeldText()
        rig.mac.focused = 1
        await rig.app.settle()
        #expect(rig.mac.presses == 0 && rig.mac.fields[1]?.text == "" && rig.mac.fields[2]?.text == "")
        #expect(rig.app.phase == .held("secret words", .focusMoved))
    }

    /// The user looks first: the text may be in the field already.
    @Test func aTextThatMayHaveArrivedIsNotInsertedAgain() async {
        rig.mac.ignoresPaste = true
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .unconfirmed) && !rig.app.canInsertHeldText)
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.mac.presses == 1 && rig.app.phase == .held("secret words", .unconfirmed))
    }

    @Test func insertNeedsATextFieldWithoutAPassword() async {
        await keepText()
        rig.mac.focused = nil
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .noField) && rig.app.missingField == .noElement)
        rig.mac.focused = 2
        rig.mac.fields[2]?.isSecure = true
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .secureField) && rig.app.isHeldTextHidden)
        #expect(rig.mac.presses == 0)
    }

    @Test func aTextNearAPasswordFieldIsNotShown() async {
        await keepText()
        #expect(!rig.app.isHeldTextHidden)
        rig.mac.fields[2]?.isSecure = true
        rig.app.toggle()
        #expect(rig.app.isHeldTextHidden, "the notice comes to the user, who is in a password field now")
        rig.app.dismiss()
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .secureField) && rig.app.isHeldTextHidden)
        rig.app.dismiss()
        rig.mac.fields[2]?.isSecure = false
        rig.mac.focused = 1
        await keepText()
        #expect(!rig.app.isHeldTextHidden)
    }

    /// `heldTextShown` and `shown` are all that the notice, Full and the list draw.
    @Test func aPasswordFieldThatComesLaterHidesTheTextForGood() async {
        await keepText()
        rig.app.lookForPasswordField()
        #expect(rig.app.heldTextShown == "secret words" && rig.app.history.entries[0].shown == "secret words")
        rig.mac.fields[1]?.isSecure = true
        rig.mac.focused = 1
        rig.app.lookForPasswordField()
        #expect(rig.app.heldTextShown == nil && rig.app.isHeldTextHidden)
        rig.mac.focused = nil
        rig.app.lookForPasswordField()
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.app.heldTextShown == nil, "a failed Insert does not show it again")
        #expect(!rig.app.history.entries[0].shown.contains("secret"))
        rig.app.copyHeldText()
        #expect(rig.mac.clipboardText == "secret words")
        #expect(!rig.app.history.entries[0].shown.contains("secret"), "the list goes on hiding it")
    }

    @Test func aHiddenTextHasNoInsert() async {
        await keepText()
        #expect(rig.app.canInsertHeldText)
        rig.mac.fields[2]?.isSecure = true
        rig.app.lookForPasswordField()
        rig.mac.fields[2]?.isSecure = false
        #expect(!rig.app.canInsertHeldText)
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.mac.presses == 0 && rig.app.phase == .held("secret words", .focusMoved))
        rig.app.toggle()
        #expect(rig.app.blockedLine == "This text waits first: copy or discard it.")
    }

    @Test func aHiddenTextStaysHiddenWhenItMakesRoom() async {
        await keepText()
        rig.mac.fields[2]?.isSecure = true
        rig.app.lookForPasswordField()
        rig.mac.fields[2]?.isSecure = false
        await rig.optionW()
        #expect(rig.app.phase == .recording && rig.app.hasEarlierText)
        #expect(!rig.app.history.entries[0].shown.contains("secret"))
        rig.app.cancel()
        await rig.app.settle()
        rig.mac.focused = 1
        await keepText()
        #expect(rig.app.heldTextShown == "secret words", "a new text begins visible")
    }

    /// Every button of the notice goes through this rule; `Pane` drops the click.
    @Test func aClickRightAfterTheNoticeCameOrMovedDoesNotCount() {
        var clicks = NoticeClicks()
        clicks.moved(at: 100)
        #expect(!clicks.counts(at: 99.9) && !clicks.counts(at: 100) && !clicks.counts(at: 100.49))
        #expect(clicks.counts(at: 100.5))
        clicks.moved(at: 101)
        #expect(!clicks.counts(at: 101.25) && clicks.counts(at: 101.5))
    }

    @Test func aLockedMacHidesTheText() async {
        await rig.record()
        rig.mac.isKeyboardProtected = true
        rig.app.interrupt()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly) && rig.app.isHeldTextHidden && rig.app.heldTextShown == nil)
    }

    @Test func eachRefusedStartOrQuitCallsForTheEyeAgain() async {
        await keepText()
        let signals = rig.app.heldSignals
        #expect(signals == 1 && rig.app.blockedLine == nil)
        rig.app.toggle()
        #expect(rig.app.heldSignals == 2)
        #expect(rig.app.blockedLine == "This text waits first: insert, copy or discard it.")
        #expect(rig.app.heldAnnouncement?.contains("waits first") == true)
        #expect(!rig.app.prepareToQuit() && rig.app.heldSignals == 3)
        // Return, Space and Esc belong to the app in front.
        for key in [UInt16(36), 49, 53] { #expect(!rig.keys.press(key)) }
        #expect(rig.mac.presses == 0 && rig.app.phase == .held("secret words", .focusMoved))
    }

    @Test func aQuitWhileAKeptTextGoesInIsRefused() async {
        await keepText()
        rig.pauses.isHeld = true
        rig.app.insertHeldText()
        await rig.wait { rig.pauses.isWaiting }
        #expect(!rig.app.prepareToQuit())
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.mac.fields[2]?.text == "secret words" && rig.mac.presses == 1)
        #expect(rig.app.phase == .notice(.quitWaited), "no quit is refused without a word")
        #expect(rig.app.prepareToQuit())
    }

    /// Between the click and the first step of the insertion.
    @Test(arguments: [true, false]) func aStopRightAfterTheClickIsNotForgotten(isQuit: Bool) async {
        await keepText()
        rig.app.insertHeldText()
        if isQuit { #expect(!rig.app.prepareToQuit()) } else { rig.app.interrupt() }
        await rig.app.settle()
        #expect(rig.mac.presses == 0 && rig.mac.transient.isEmpty && rig.mac.hasOldClipboard)
        #expect(rig.app.phase == .held("secret words", .focusMoved), "kept for the reason it had")
        #expect(rig.app.isBlockedByHeldText == isQuit)
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.mac.fields[2]?.text == "secret words" && rig.app.phase == .idle, "a new click counts again")
    }

    @Test(arguments: [CGRect(x: 0, y: 0, width: 1_440, height: 875), CGRect(x: -1_920, y: 200, width: 1_920, height: 1_055),
                      CGRect(x: 0, y: 0, width: 800, height: 200)])
    func theNoticeIsInTheUpperMiddleOfItsScreen(screen: CGRect) {
        let frame = FacePlace.notice(CGSize(width: 380, height: 190), in: screen)
        #expect(screen.contains(frame) && frame.midX == screen.midX)
        #expect(screen.maxY - frame.maxY <= 24)
    }
}
