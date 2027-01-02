import Foundation
import Testing
@testable import VoiceMacCore

/// The shortcut while a kept text waits: a new recording only when that text is in the list at this moment.
@MainActor struct NewRecordingTests {
    let rig = Rig()
    private var starts: Int { rig.microphone.starts }

    private func say(_ text: String) { rig.transcriber.transcript = Transcript(text: text, isComplete: true) }

    /// Starts in field 1 and stops in field 2.
    private func keep(_ text: String) async {
        say(text)
        rig.mac.focused = 1
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held(text, .focusMoved))
    }

    private func expectRefusal(_ text: String, _ reason: Reason) async {
        let before = starts, signals = rig.app.heldSignals
        rig.log.events = []
        await rig.optionW()
        #expect(rig.app.phase == .held(text, reason) && starts == before)
        #expect(rig.app.heldSignals == signals + 1 && rig.app.blockedLine?.contains("not in Past Transcriptions") == true)
        #expect(rig.log.events == [.ignoredPress(.textKept)])
    }

    @Test(arguments: [ViewMode.mini, .full]) func aSavedTextMakesRoomAtOnce(view: ViewMode) async {
        rig.app.switchView(to: view)
        await keep("old")
        #expect(rig.app.isHeldTextSaved)
        await rig.optionW()
        #expect(rig.app.phase == .recording && starts == 2)
        #expect(rig.app.history.entries.map(\.text) == ["old"])
        #expect(rig.app.history.entries[0].kept == .focusMoved && rig.app.hasEarlierText)
    }

    @Test func theNewRecordingInsertsOnlyItsOwnText() async {
        await keep("old")
        say("new")
        await rig.optionW()
        await rig.optionW()
        #expect(rig.mac.fields[2]?.text == "new" && rig.mac.fields[1]?.text == "")
        #expect(rig.mac.presses == 1 && rig.mac.transient == ["new"] && rig.mac.hasOldClipboard)
        #expect(rig.app.phase == .idle)
        #expect(rig.app.history.entries.map(\.text) == ["new", "old"])
        #expect(rig.app.history.entries.map(\.kept) == [nil, .focusMoved])
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.mac.presses == 1, "nothing is left for Insert")
    }

    @Test func aRemovedTextWaitsFirst() async {
        await keep("old")
        rig.app.removePastText(rig.app.history.entries[0].id)
        await expectRefusal("old", .focusMoved)
    }

    @Test func anEmptiedListMeansNotSaved() async {
        await keep("old")
        rig.app.clearHistory()
        await expectRefusal("old", .focusMoved)
        rig.app.copyHeldText()
        await rig.optionW()
        #expect(rig.app.phase == .recording)
    }

    /// The number alone proves nothing.
    @Test func anotherTextUnderTheSameNumberMeansNotSaved() async {
        await keep("old")
        var other = History()
        let id = other.add("other", at: .now, engine: .apple, seconds: 1)
        #expect(id == rig.app.heldID)
        rig.app.history = other
        await expectRefusal("old", .focusMoved)
    }

    /// The same words are in the list already, but this text is not.
    @Test func aTextNearAPasswordFieldWaitsFirst() async {
        say("same")
        await rig.record()
        await rig.optionW()
        rig.mac.fields[2]?.isSecure = true
        rig.mac.focused = 1
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.history.entries.count == 1 && !rig.app.isHeldTextSaved)
        await expectRefusal("same", .secureField)
    }

    @Test func twoKeptTextsStayApart() async {
        await keep("old")
        #expect(!rig.app.hasEarlierText)
        await rig.optionW()
        say("second")
        rig.mac.focused = 1
        await rig.optionW()
        #expect(rig.app.phase == .held("second", .focusMoved) && rig.app.hasEarlierText)
        #expect(rig.app.history.entries.map(\.text) == ["second", "old"])
        #expect(rig.app.history.entries.map(\.isWaiting) == [false, true])
        rig.app.insertHeldText()
        await rig.app.settle()
        #expect(rig.mac.fields[1]?.text == "second" && rig.mac.presses == 1)
        #expect(rig.app.history.entries.map(\.kept) == [nil, .focusMoved])
        #expect(rig.app.hasEarlierText, "Insert concerned only the text in the notice")
        rig.app.copyPastText(rig.app.history.entries[1].id)
        #expect(rig.mac.clipboardText == "old" && !rig.app.hasEarlierText)
    }

    @Test func aCancelledNewRecordingKeepsTheOldText() async {
        await keep("old")
        await rig.optionW()
        await rig.escape()
        #expect(rig.app.phase == .idle && rig.app.hasEarlierText)
        #expect(rig.app.history.entries.map(\.text) == ["old"])
    }

    @Test func theButtonAndTheMenuKeepTheirRule() async {
        await keep("old")
        rig.app.toggle()
        await rig.app.settle()
        #expect(rig.app.phase == .held("old", .focusMoved) && starts == 1)
        #expect(rig.app.blockedLine == "This text waits first: insert, copy or discard it.")
    }

    @Test func aQuitAsksForAnEarlierText() async {
        await keep("old")
        await rig.optionW()
        #expect(!rig.app.prepareToQuit())
        #expect(rig.app.phase == .recording, "the refused quit throws nothing away")
        #expect(rig.app.isHistoryOpen && rig.app.quitLine != nil)
        rig.app.removePastText(rig.app.history.entries[0].id)
        #expect(rig.app.quitLine == nil && rig.app.quitQuestion == .dictation, "only the recording is left to ask about")
        #expect(!rig.app.prepareToQuit() && rig.app.quitLine == nil)
        #expect(rig.app.phase == .recording && rig.microphone.isOpen, "nothing ends before the yes")
        #expect(rig.app.prepareToQuit(confirmed: .dictation))
        await rig.app.settle()
        await keep("later")
        await rig.optionW()
        #expect(rig.app.hasEarlierText && rig.app.quitLine == nil, "an old question does not come back")
    }

    /// No second quit in between, which would ask anew.
    @Test func anAnsweredQuitQuestionDoesNotComeBack() async {
        await keep("old")
        await rig.optionW()
        #expect(!rig.app.prepareToQuit() && rig.app.quitLine != nil)
        rig.app.copyPastText(rig.app.history.entries[0].id)
        #expect(rig.app.quitLine == nil)
        say("second")
        rig.mac.focused = 1
        await rig.optionW()
        #expect(rig.app.phase == .held("second", .focusMoved))
        await rig.optionW()
        #expect(rig.app.phase == .recording && rig.app.hasEarlierText && rig.app.quitLine == nil)
    }

    @Test func aTextThatWaitsIsNotPushedOutOfTheList() {
        var history = History()
        let id = history.add("old", at: .now, engine: .apple, seconds: 1)
        history.setWaiting(id, true)
        for number in 0..<60 { history.add("\(number)", at: .now, engine: .apple, seconds: 1) }
        #expect(history.entries.count == 50 && history.has("old", id: id))
        history.add(String(repeating: "a", count: History.maximumCharacters + 1), at: .now, engine: .apple, seconds: 1)
        #expect(history.entries.count == 2 && history.has("old", id: id))
    }
}
