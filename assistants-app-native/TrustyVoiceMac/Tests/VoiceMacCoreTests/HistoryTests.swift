import AppKit
import Testing
@testable import VoiceMacCore

@MainActor struct HistoryTests {
    let rig = Rig()
    private var texts: [String] { rig.app.history.entries.map(\.text) }

    private func dictate(_ text: String) async {
        rig.transcriber.transcript = Transcript(text: text, isComplete: true)
        await rig.record()
        await rig.optionW()
    }

    @Test func insertedTextsAreListedNewestFirst() async {
        await dictate("one")
        await dictate("two")
        #expect(texts == ["two", "one"])
        #expect(rig.app.history.entries[0].date >= rig.app.history.entries[1].date)
    }

    @Test func textsThatDidNotArriveAreListedToo() async {
        rig.mac.ignoresPaste = true
        await dictate("unconfirmed")
        rig.app.dismiss()
        rig.permissions.accessibility = false
        await dictate("no permission")
        rig.app.dismiss()
        rig.permissions.accessibility = true
        await rig.record()
        rig.mac.focused = 2
        rig.transcriber.transcript = Transcript(text: "moved", isComplete: true)
        await rig.optionW()
        rig.app.dismiss()
        rig.transcriber.transcript = Transcript(text: "half", isComplete: false)
        await rig.record()
        await rig.optionW()
        rig.app.dismiss()
        #expect(texts == ["half", "moved", "no permission", "unconfirmed"])
    }

    /// Nobody knows then which field had the focus. The login window may protect the keyboard already, or not yet.
    @Test(arguments: [false, true]) func aLockedMacKeepsTheTextOutOfTheList(isProtected: Bool) async {
        await rig.record()
        rig.mac.isKeyboardProtected = isProtected
        rig.app.interrupt()
        await rig.app.settle()
        #expect(texts.isEmpty && rig.app.lastText == nil)
    }

    @Test func cancelledTextsAreNotListed() async {
        await rig.record()
        await rig.escape()
        #expect(texts.isEmpty)
    }

    /// Secure at the start, at the end, or both; the other field is an ordinary one.
    @Test(arguments: [(true, false), (false, true), (true, true)])
    func textsNearAPasswordFieldAreNotListed(start: Bool, end: Bool) async {
        rig.mac.fields[1]?.isSecure = start
        rig.mac.fields[2]?.isSecure = end
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(texts.isEmpty)
        #expect(rig.mac.presses == 0)
    }

    @Test func aProtectedKeyboardCountsWithoutAccessibility() async {
        rig.permissions.accessibility = false
        rig.mac.focused = nil
        rig.mac.isKeyboardProtected = true
        await rig.record()
        rig.mac.isKeyboardProtected = false
        await rig.optionW()
        #expect(texts.isEmpty)
    }

    @Test func aBrokenRecordingInAPasswordFieldIsNotListed() async {
        rig.mac.fields[2]?.isSecure = true
        await rig.record()
        rig.mac.focused = 2
        rig.microphone.broke?()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly))
        #expect(texts.isEmpty)
    }

    @Test func aStopInAPasswordFieldCountsAfterMovingOn() async {
        rig.mac.fields[2]?.isSecure = true
        await rig.record()
        rig.mac.focused = 2
        rig.keys.press(13, .option)
        rig.mac.focused = 1
        rig.mac.inputCount += 1
        await rig.app.settle()
        #expect(texts.isEmpty)
    }

    @Test func aStopInAPasswordFieldCountsAfterALock() async {
        rig.mac.fields[2]?.isSecure = true
        await rig.record()
        rig.mac.focused = 2
        rig.keys.press(13, .option)
        rig.app.interrupt()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly))
        #expect(texts.isEmpty)
    }

    @Test func aTextForAPasswordFieldIsNotTheLastText() async {
        rig.mac.fields[1]?.isSecure = true
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .secureField))
        #expect(rig.app.lastText == nil)
        rig.app.copyHeldText()
        #expect(rig.mac.clipboardText == "secret words")
    }

    @Test func copyLastTextTakesTheNewestEntry() async {
        await dictate("one")
        await dictate("two")
        rig.app.copyLastText()
        #expect(rig.mac.clipboardText == "two")
        rig.app.removePastText(rig.app.history.entries[0].id)
        rig.app.copyLastText()
        #expect(rig.mac.clipboardText == "one")
        rig.app.clearHistory()
        #expect(rig.app.lastText == nil)
    }

    @Test func copyLastTextDuringAnInsertionWaitsToo() async {
        await dictate("one")
        rig.mac.fields[1]?.text = ""
        rig.mac.whenWritten = { [rig] in
            rig.mac.whenWritten = {}
            rig.app.copyLastText()
        }
        await dictate("two")
        #expect(rig.mac.fields[1]?.text == "two")
        #expect(rig.mac.clipboardText == "one")
    }

    @Test func aNewerCopyByAnotherAppBeatsAWaitingCopy() async {
        await dictate("one")
        let id = rig.app.history.entries[0].id
        rig.mac.whenWritten = { [rig] in rig.app.copyPastText(id) }
        rig.mac.whenPressed = { [rig] in rig.mac.put([[("public.utf8-plain-text", Data("theirs".utf8))]]) }
        await dictate("two")
        #expect(rig.mac.clipboardText == "theirs")
        #expect(rig.app.copiedID == nil)
    }

    @Test func anEntryClearedWhileItsCopyWaitsIsStillCopied() async {
        await dictate("one")
        let id = rig.app.history.entries[0].id
        rig.mac.whenWritten = { [rig] in
            rig.app.copyPastText(id)
            rig.app.clearHistory()
        }
        await dictate("two")
        #expect(rig.mac.clipboardText == "one")
        #expect(texts == ["two"])
    }

    @Test func theListIsBounded() {
        var history = History()
        for number in 0..<60 { history.add("\(number)", at: .now, engine: .apple, seconds: 1) }
        #expect(history.entries.count == 50)
        #expect(history.entries.first?.text == "59")
        #expect(history.entries.last?.text == "10")
        history.add(String(repeating: "a", count: History.maximumCharacters - 2), at: .now, engine: .apple, seconds: 1)
        #expect(history.entries.map(\.text.count) == [History.maximumCharacters - 2, 2])
        history.add(String(repeating: "b", count: History.maximumCharacters + 1), at: .now, engine: .apple, seconds: 1)
        #expect(history.entries.count == 1)
    }

    @Test func entriesAreRemovedAndCleared() async {
        for text in ["one", "two", "three"] { await dictate(text) }
        rig.app.removePastText(rig.app.history.entries[1].id)
        #expect(texts == ["three", "one"])
        rig.app.clearHistory()
        #expect(texts.isEmpty)
    }

    @Test func aNewStartBeginsWithAnEmptyList() async {
        await dictate("one")
        #expect(Rig(store: rig.store).app.history.entries.isEmpty)
    }

    @Test func copyPutsTheTextOnTheClipboardAndPressesNothing() async {
        await dictate("one")
        let entry = rig.app.history.entries[0]
        rig.app.copyPastText(entry.id)
        #expect(rig.mac.clipboardText == "one")
        #expect(rig.app.copiedID == entry.id)
        #expect(rig.mac.presses == 1)
        // Only the insertion was transient; this is the user's own copy.
        #expect(rig.mac.transient == ["one"])
    }

    @Test func aCopyDuringAnInsertionWinsAndIsNotPasted() async {
        await dictate("one")
        let id = rig.app.history.entries[0].id
        rig.mac.fields[1]?.text = ""
        rig.mac.whenWritten = { [rig] in rig.app.copyPastText(id) }
        await dictate("two")
        #expect(rig.mac.fields[1]?.text == "two")
        #expect(rig.mac.clipboardText == "one")
    }

    /// Our text is not on the clipboard yet, so nothing has to come back first.
    @Test func aCopyWhileTheFieldIsAskedAgainIsNotLost() async {
        await dictate("one")
        await rig.record()
        rig.mac.emptyLooks = 1_000
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        await rig.wait { rig.pauses.isWaiting }
        rig.app.copyLastText()
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .held("one", .focusMoved))
        #expect(rig.mac.clipboardText == "one")
        #expect(rig.app.copiedID != nil)
    }

    /// The user's copy counts as the old content, which comes back after the paste.
    @Test func aCopyWhileTheFieldIsAskedAgainOutlivesThePaste() async {
        await dictate("one")
        rig.mac.fields[1]?.text = ""
        rig.transcriber.transcript = Transcript(text: "two", isComplete: true)
        await rig.record()
        rig.mac.emptyLooks = 5
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        await rig.wait { rig.pauses.isWaiting }
        rig.app.copyLastText()
        rig.mac.emptyLooks = 0
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.mac.fields[1]?.text == "two")
        #expect(rig.mac.presses == 2, "one for each text")
        #expect(rig.mac.clipboardText == "one")
        #expect(rig.app.copiedID != nil)
    }

    /// The window for recordings copies through the same rule.
    @Test func anotherCopyDuringAnInsertionIsNotPastedEither() async {
        var isCopied = false
        rig.mac.whenWritten = { [rig] in rig.app.copy("a turn") { isCopied = true } }
        await dictate("two")
        #expect(rig.mac.fields[1]?.text == "two")
        #expect(rig.mac.clipboardText == "a turn")
        #expect(isCopied)
    }

    @Test func theListDisturbsNoRecordingAndNoTarget() async {
        await dictate("one")
        await rig.record()
        rig.app.toggleHistory()
        rig.app.copyPastText(rig.app.history.entries[0].id)
        rig.app.clearHistory()
        #expect(rig.app.phase == .recording)
        #expect(rig.keys.keys[.toggle] != nil && rig.keys.keys[.cancel] != nil)
        await rig.optionW()
        #expect(rig.mac.presses == 2)
        #expect(rig.mac.clipboardText == "one")
        // The list stays open after the insertion until the user closes it.
        #expect(rig.app.isPaneVisible)
        rig.app.toggleHistory()
        #expect(!rig.app.isPaneVisible)
    }

    @Test func theMenuOpensTheList() {
        rig.app.openHistory()
        #expect(rig.app.isPaneVisible && rig.app.isHistoryOpen)
        rig.app.dismiss()
        #expect(!rig.app.isPaneVisible)
    }

    @Test func anOrdinaryCopyHasNoTransientMark() {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        #expect(PasteboardClipboard(board).write("mine"))
        #expect(board.string(forType: .string) == "mine")
        #expect((board.types ?? []).contains(PasteboardClipboard.transientType) == false)
    }
}
