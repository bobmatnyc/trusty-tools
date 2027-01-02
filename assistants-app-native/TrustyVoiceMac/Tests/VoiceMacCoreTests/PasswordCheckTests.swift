import ApplicationServices
import Testing
@testable import VoiceMacCore

/// A text that could come from a password field is not kept, and an ordinary one is.
@MainActor struct PasswordCheckTests {
    let rig = Rig()

    private func answer(after time: Duration = .zero, inputs: Int = 0, _ first: FocusLook<Int>, _ second: FocusLook<Int>) -> SecureAnswer {
        var looks = [first, second]
        return PasswordCheck.answer(elapsed: { time }, inputs: { inputs }, isSame: { $0 == $1 }) { looks.removeFirst() }
    }

    /// The text went into the field, and nothing in this app has it any more.
    private func expectInsertedAndNotKept() {
        #expect(rig.mac.fields[1]?.text == "secret words" && rig.app.phase == .idle)
        #expect(rig.app.history.entries.isEmpty && rig.app.lastText == nil)
        #expect(rig.log.events.contains(.passwordUnknown))
    }

    @Test func twoEqualLooksAreAnAnswer() {
        #expect(answer(.found(1, isPassword: false), .found(1, isPassword: false)) == .noPassword)
        #expect(answer(.found(1, isPassword: true), .found(1, isPassword: true)) == .password)
        #expect(answer(.found(1, isPassword: false), .found(1, isPassword: true)) == .password)
        #expect(answer(.nothing, .nothing) == .noPassword)
    }

    @Test func aChangeOrAnErrorIsNoAnswer() {
        #expect(answer(.found(1, isPassword: false), .found(2, isPassword: false)) == .unknown)
        #expect(answer(.found(1, isPassword: false), .nothing) == .unknown)
        #expect(answer(.nothing, .found(1, isPassword: false)) == .unknown)
        #expect(answer(.failed, .found(1, isPassword: false)) == .unknown)
        #expect(answer(.found(1, isPassword: false), .failed) == .unknown)
    }

    @Test func aLateFirstLookIsNoAnswer() {
        let field = FocusLook.found(1, isPassword: false)
        #expect(answer(after: PasswordCheck.limit, field, field) == .noPassword)
        #expect(answer(after: PasswordCheck.limit + .milliseconds(1), field, field) == .unknown)
        #expect(answer(after: .seconds(1), .nothing, .nothing) == .unknown)
    }

    /// A Tab or a click before the first look, wherever that look finds the focus.
    @Test func aKeyPressOrClickBeforeTheFirstLookIsNoAnswer() {
        let field = FocusLook.found(1, isPassword: false)
        #expect(answer(inputs: 1, field, field) == .unknown && answer(inputs: 1, .nothing, .nothing) == .unknown)
    }

    /// `cannotComplete` is a time-out or an app that ended, `invalidUIElement` a field or an app that is gone.
    @Test(arguments: [AXError.cannotComplete, .invalidUIElement, .failure, .apiDisabled, .notImplemented])
    func anErrorOfMacOSIsNotAnEmptyAnswer(error: AXError) {
        #expect(FocusReply(error) == .failed)
    }

    @Test func anAppCanAnswerThatThereIsNoField() {
        #expect(FocusReply(.noValue) == .absent && FocusReply(.attributeUnsupported) == .absent)
        #expect(FocusReply(.success) == .value)
    }

    @Test func anOrdinaryDictationIsStillListed() async {
        await rig.record()
        await rig.optionW()
        #expect(rig.app.history.entries.map(\.text) == ["secret words"] && rig.app.lastText == "secret words")
        #expect(!rig.log.events.contains(.passwordUnknown))
    }

    /// The user leaves a password field with Tab, faster than the app can be asked.
    @Test func aTabRightAfterTheStopKeepsTheTextOutOfTheList() async {
        await rig.record()
        rig.mac.focused = 2
        rig.mac.inputCount += 1
        rig.keys.press(13, .option)
        rig.mac.inputCount += 1
        rig.mac.focused = 1
        await rig.app.settle()
        expectInsertedAndNotKept()
    }

    /// The press itself is counted before the stop, and macOS does not count the repeats of a held key. What the user types
    /// after the first look changes nothing while the focus stays.
    @Test(arguments: [0, 1, 5]) func theKeyPressOfTheStopDoesNotCount(later: Int) async {
        await rig.record()
        rig.mac.betweenChecks = { [mac = rig.mac] in mac.inputCount += later }
        rig.mac.inputCount += 1
        await rig.optionW()
        #expect(rig.app.phase == .idle && rig.app.history.entries.count == 1 && !rig.log.events.contains(.passwordUnknown))
    }

    @Test func theClickOfTheStopDoesNotCount() async {
        await rig.record()
        rig.mac.inputCount += 1
        rig.app.toggle()
        await rig.app.settle()
        #expect(rig.app.phase == .idle && rig.app.history.entries.count == 1 && !rig.log.events.contains(.passwordUnknown))
    }

    /// Codex or Chrome that hides its fields, and the desktop. The text can be read, inserted and found in the list.
    @Test func aTextWithoutAFieldIsStillShownAndListed() async {
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .noField) && rig.app.heldTextShown == "secret words")
        #expect(rig.app.canInsertHeldText && rig.app.isHeldTextSaved && rig.app.history.entries.count == 1)
    }

    /// The user moved during the recording, before the stop.
    @Test func aTextWhoseFieldIsGoneIsStillShownAndListed() async {
        await rig.record()
        rig.mac.focused = nil
        rig.mac.fields[1] = nil
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved) && rig.app.heldTextShown == "secret words")
        #expect(rig.app.canInsertHeldText && rig.app.history.entries.count == 1)
    }

    @Test func anErrorKeepsTheTextOutOfTheList() async {
        rig.mac.checkFails = true
        await rig.record()
        await rig.optionW()
        expectInsertedAndNotKept()
    }

    @Test func aTimeOutKeepsTheTextOutOfTheList() async {
        await rig.record()
        rig.mac.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.mac.isAsked }
        rig.mac.answer()
        await rig.app.settle()
        expectInsertedAndNotKept()
    }

    /// The words stay with the user: hidden, and Copy has them.
    @Test func aKeptTextAfterAnErrorIsHiddenAndCanBeCopied() async {
        rig.mac.checkFails = true
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved) && rig.app.heldTextShown == nil)
        #expect(!rig.app.canInsertHeldText && rig.app.history.entries.isEmpty)
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved), "no new recording takes its place")
        rig.app.copyHeldText()
        #expect(rig.mac.clipboardText == "secret words")
    }

    @Test func anotherFieldDuringTheCheckKeepsTheTextOutOfTheList() async {
        await rig.record()
        rig.mac.focused = 2
        rig.mac.betweenChecks = { [mac = rig.mac] in mac.focused = 1 }
        await rig.optionW()
        expectInsertedAndNotKept()
    }

    /// Also when the app that was in front ended.
    @Test(arguments: [20, nil] as [Int32?]) func anotherAppInFrontDuringTheCheckDoesToo(app: Int32?) async {
        await rig.record()
        rig.mac.betweenChecks = { [mac = rig.mac] in mac.app = app }
        await rig.optionW()
        #expect(rig.app.history.entries.isEmpty && rig.log.events.contains(.passwordUnknown))
    }

    /// The user clicks into a password field while speaking, and the lid closes.
    @Test func aLockInAPasswordFieldKeepsTheTextPrivate() async {
        rig.mac.fields[2]?.isSecure = true
        await rig.record()
        rig.mac.focused = 2
        rig.app.interrupt()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly) && rig.app.heldTextShown == nil)
        #expect(rig.app.history.entries.isEmpty && rig.app.lastText == nil && !rig.app.canInsertHeldText)
        #expect(rig.mac.presses == 0 && rig.log.events.contains(.passwordUnknown))
    }

    @Test func aLockDuringAnOrdinaryDictationKeepsTheWordsForCopy() async {
        await rig.record()
        rig.app.interrupt()
        await rig.app.settle()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly), "no new recording takes its place")
        rig.app.copyHeldText()
        #expect(rig.mac.clipboardText == "secret words")
    }

    /// Nobody can be asked then, as before; the protected keyboard still counts.
    @Test func withoutThePermissionTheTextIsStillShown() async {
        rig.permissions.accessibility = false
        rig.mac.checkFails = true
        await rig.record()
        await rig.optionW()
        #expect(rig.app.heldTextShown == "secret words" && rig.app.history.entries.count == 1)
    }

    // The two exceptions: the text is listed without an answer, but never when the keyboard was protected.

    /// At the stop only. `aProtectedKeyboardCountsWithoutAccessibility` has the start.
    @Test(arguments: [false, true]) func withoutThePermissionTheProtectedKeyboardCountsAtTheStop(isProtected: Bool) async {
        rig.permissions.accessibility = false
        await rig.record()
        rig.mac.isKeyboardProtected = isProtected
        rig.keys.press(13, .option)
        rig.mac.isKeyboardProtected = false
        await rig.app.settle()
        #expect(rig.app.history.entries.isEmpty == isProtected && (rig.app.heldTextShown == nil) == isProtected)
    }

    @Test(arguments: [false, true]) func aTimeOutAtTheStartLeavesTheProtectedKeyboard(isProtected: Bool) async {
        rig.mac.emptyLooks = 1
        rig.mac.isKeyboardProtected = isProtected
        rig.keys.press(13, .option)
        rig.mac.isKeyboardProtected = false
        await rig.app.settle()
        #expect(rig.app.phase == .recording && rig.mac.emptyLooks == 0)
        await rig.optionW()
        #expect(rig.app.history.entries.isEmpty == isProtected)
    }

    @Test(arguments: [false, true]) func aTimeOutBeforeTheInsertionLeavesTheProtectedKeyboard(isProtected: Bool) async {
        await rig.record()
        rig.transcriber.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isFinishing }
        // The check of the stop is over.
        await rig.letOthersRun()
        rig.mac.emptyLooks = 1
        rig.mac.isKeyboardProtected = isProtected
        rig.transcriber.releaseFinish()
        await rig.app.settle()
        #expect(rig.mac.emptyLooks == 0 && !rig.log.events.contains(.passwordUnknown))
        #expect(rig.app.history.entries.isEmpty == isProtected)
    }

    @Test func anAnswerAfterACancelChangesNothing() async {
        await rig.record()
        rig.mac.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.mac.isAsked }
        rig.app.cancel()
        let events = rig.log.events
        rig.mac.answer()
        await rig.app.settle()
        await rig.letOthersRun()
        #expect(rig.app.phase == .idle && rig.app.history.entries.isEmpty && rig.log.events == events)
        #expect(rig.mac.presses == 0)
    }

    /// The old question had no good answer; the new text is an ordinary one.
    @Test func anAnswerAfterANewStartSaysNothingAboutTheNewText() async {
        await rig.record()
        rig.mac.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.mac.isAsked }
        rig.app.cancel()
        await rig.record()
        #expect(rig.app.phase == .recording)
        rig.mac.answer()
        await rig.letOthersRun()
        await rig.optionW()
        #expect(rig.app.phase == .idle && rig.app.history.entries.map(\.text) == ["secret words"])
        #expect(!rig.log.events.contains(.passwordUnknown))
    }
}
