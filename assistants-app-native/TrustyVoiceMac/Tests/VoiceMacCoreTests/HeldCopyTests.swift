import Foundation
import Testing
@testable import VoiceMacCore

/// A kept text stays after Copy, and holds up nothing once it is copied.
@MainActor struct HeldCopyTests {
    let rig = Rig()

    /// The user goes to field 2 before the stop, so the text is kept.
    private func keepText(in view: ViewMode = .mini) async {
        rig.app.switchView(to: view)
        rig.mac.focused = 1
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved) && rig.app.heldCopy == nil)
    }

    /// The menu calls the same as the Start button.
    private func start(byShortcut: Bool) async {
        if byShortcut { rig.keys.press(13, .option) } else { rig.app.toggle() }
        await rig.app.settle()
    }

    private func otherAppCopies() { rig.mac.put([[("public.utf8-plain-text", Data("other".utf8))]]) }

    @Test(arguments: [ViewMode.mini, .full]) func eachCopyWritesTheWholeTextAgain(view: ViewMode) async {
        await keepText(in: view)
        let signals = rig.app.heldSignals, place = rig.app.heldPlace
        let expected: HeldPlace = view == .mini ? .mini : .notice
        #expect(place == expected)
        for (index, line) in ["Copied.", "Copied 2 times.", "Copied 3 times."].enumerated() {
            otherAppCopies()
            #expect(rig.mac.clipboardText == "other")
            #expect(rig.app.copyHeldText() == line, "VoiceOver says it at each click")
            #expect(rig.mac.clipboardText == "secret words" && rig.mac.transient.count == index + 1)
            #expect(rig.app.heldCopy?.line == line && rig.app.heldTextShown == "secret words")
            if view == .mini { #expect(rig.app.heldWords?.lines == ["You moved to another place.", line]) }
        }
        #expect(rig.app.phase == .held("secret words", .focusMoved) && rig.app.heldPlace == place)
        #expect(rig.app.heldSignals == signals, "the buttons do not wait again")
    }

    /// Full has the keyboard, so it shows the text itself.
    @Test func inFullTheTextStaysToo() async {
        await keepText(in: .full)
        rig.app.fullIs(inDock: false, hidden: false, onThisSpace: true, hasKeyboard: true)
        for _ in 0..<2 {
            otherAppCopies()
            rig.app.copyHeldText()
            #expect(rig.mac.clipboardText == "secret words" && rig.app.heldPlace == .full && rig.app.heldTextShown == "secret words")
        }
    }

    @Test func aFailedCopySaysSoAndCanBeTriedAgain() async {
        await keepText()
        rig.mac.refusesText = true
        #expect(rig.app.copyHeldText() == "Not copied. Try again.")
        #expect(rig.app.heldWords?.lines.last == "Not copied. Try again." && rig.app.heldWords?.text == "secret words")
        #expect(rig.mac.hasOldClipboard && !rig.app.prepareToQuit(), "it still waits first")
        rig.app.toggle()
        await rig.app.settle()
        #expect(rig.app.isBlockedByHeldText && rig.microphone.starts == 1)
        rig.mac.refusesText = false
        #expect(rig.app.copyHeldText() == "Copied.")
        #expect(rig.mac.clipboardText == "secret words" && rig.app.heldWords?.lines.last == "Copied." && !rig.app.isBlockedByHeldText)
    }

    @Test func discardAfterACopyTakesTheText() async {
        await keepText()
        rig.app.copyHeldText()
        rig.app.dismiss()
        #expect(rig.app.phase == .idle && rig.app.heldWords == nil && rig.mac.clipboardText == "secret words")
        #expect(rig.app.copyHeldText() == nil && rig.mac.transient.count == 1)
    }

    /// As before, also for a text that is not in the list, and without an orange point.
    @Test(arguments: [(true, true), (true, false), (false, true), (false, false)] as [(Bool, Bool)])
    func theNextDictationStartsAtOnce(byShortcut: Bool, isListed: Bool) async {
        await keepText()
        if !isListed { rig.app.clearHistory() }
        rig.app.copyHeldText()
        rig.transcriber.transcript = Transcript(text: "new words", isComplete: true)
        await start(byShortcut: byShortcut)
        #expect(rig.app.phase == .recording && rig.microphone.starts == 2 && !rig.app.hasEarlierText)
        let listed: [String] = isListed ? ["secret words"] : []
        #expect(rig.app.history.entries.map(\.text) == listed)
        await start(byShortcut: byShortcut)
        #expect(rig.app.phase == .idle && rig.mac.fields[2]?.text == "new words" && rig.mac.presses == 1, "only the new text goes in")
        #expect(rig.mac.clipboardText == "secret words", "the copy is on the clipboard again")
    }

    @Test func aNewTextBeginsWithoutACopy() async {
        await keepText()
        rig.app.copyHeldText()
        await keepText()
        #expect(!rig.app.prepareToQuit() && rig.app.isBlockedByHeldText)
    }

    @Test func aCopiedTextRefusesNoQuit() async {
        await keepText()
        #expect(!rig.app.prepareToQuit())
        rig.app.copyHeldText()
        #expect(rig.app.quitQuestion == nil && rig.app.prepareToQuit())
        #expect(rig.mac.clipboardText == "secret words")
    }

    /// The text no longer stops the quit, so the meeting must not end without a question.
    @Test func aMeetingBesideACopiedTextIsAskedAbout() async {
        await keepText()
        #expect(rig.app.desk.take(.meeting) { _ in } == true)
        #expect(rig.app.quitQuestion == nil && !rig.app.prepareToQuit())
        rig.app.copyHeldText()
        #expect(rig.app.quitQuestion == .meeting && !rig.app.prepareToQuit())
        #expect(rig.app.prepareToQuit(confirmed: .meeting))
    }

    /// It may be a password, so it goes with its copy, as before. A copy that failed takes nothing.
    @Test func aHiddenTextStaysHiddenAndGoesWithItsCopy() async {
        rig.mac.fields[1]?.isSecure = true
        await rig.record()
        await rig.optionW()
        rig.log.events = []
        rig.mac.refusesText = true
        #expect(rig.app.copyHeldText() == "Not copied. Try again.")
        #expect(rig.app.phase == .held("secret words", .secureField) && rig.app.heldTextShown == nil && rig.app.heldWords?.text == nil)
        rig.mac.refusesText = false
        #expect(rig.app.copyHeldText() == "Copied.")
        #expect(rig.app.phase == .idle && rig.mac.transient == ["secret words"])
        #expect(rig.app.history.entries.isEmpty && rig.log.events.isEmpty)
    }

    @Test func manyCopiesMakeNoEntryAndNoInsertion() async {
        await keepText()
        let entries = rig.app.history.entries
        rig.log.events = []
        for _ in 0..<5 { rig.app.copyHeldText() }
        await rig.app.settle()
        #expect(rig.app.history.entries == entries && entries.count == 1)
        #expect(rig.mac.presses == 0 && rig.mac.fields[1]?.text == "" && rig.mac.fields[2]?.text == "" && rig.log.events.isEmpty)
    }

    @Test func insertAfterACopyPutsItInOnce() async {
        await keepText()
        rig.app.copyHeldText()
        rig.mac.focused = nil
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .noField) && rig.app.heldCopy == nil, "the new reason is shown")
        rig.mac.focused = 2
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.app.phase == .idle && rig.mac.fields[2]?.text == "secret words" && rig.mac.presses == 1)
    }

    /// The list never took a text away for a copy.
    @Test func aTextInTheListCanBeCopiedAgainToo() async {
        await keepText()
        await rig.optionW()
        await rig.escape()
        let id = rig.app.history.entries[0].id
        for _ in 0..<2 {
            otherAppCopies()
            rig.app.copyPastText(id)
            #expect(rig.mac.clipboardText == "secret words" && rig.app.copiedID == id)
        }
        #expect(rig.app.history.entries.map(\.text) == ["secret words"] && !rig.app.hasEarlierText)
    }
}
