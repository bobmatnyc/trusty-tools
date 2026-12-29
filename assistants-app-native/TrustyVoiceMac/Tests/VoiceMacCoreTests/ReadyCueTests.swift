import Foundation
import Testing
@testable import VoiceMacCore

/// Stands in for the observer of `FocusWatcher`.
@MainActor private final class FakeWatch {
    /// The last one stays.
    var answers: [WatchAnswer] = [.attached]
    private(set) var apps: [Int32] = []
    func attach(_ app: Int32) -> WatchAnswer {
        apps.append(app)
        return answers.count > 1 ? answers.removeFirst() : answers[0]
    }
}

/// The cue of the folded Mini: the focused field takes text. `FocusWatcher` calls `appChanged`, `focusChanged` and `appEnded`.
@MainActor struct ReadyCueTests {
    let rig = Rig()
    private let watch = FakeWatch()

    private func focus(_ field: Int?) {
        rig.mac.focused = field
        if rig.app.watchedApp == nil { bring(10) } else { rig.app.focusChanged() }
    }

    private func bring(_ app: Int32) {
        rig.mac.app = app
        rig.app.appChanged(to: app) { [watch] in watch.attach($0) }
    }

    /// An app that starts slowly has its field before it can tell about it.
    @Test func withoutNewsOfTheFocusThereIsNoCue() async {
        watch.answers = [.notYet]
        focus(1)
        await rig.app.cueWork?.value
        rig.app.focusChanged()
        #expect(!rig.app.isReadyToDictate && rig.mac.placeLooks == 0 && watch.apps.count == 5)
    }

    @Test func aLateObserverBringsTheCueAndTakesItAway() async {
        watch.answers = [.notYet, .notYet, .notYet, .attached]
        focus(1)
        #expect(!rig.app.isReadyToDictate && rig.mac.placeLooks == 0)
        await rig.app.cueWork?.value
        #expect(rig.app.isReadyToDictate && watch.apps.count == 4)
        focus(nil)
        #expect(!rig.app.isReadyToDictate)
    }

    @Test func anAppThatRefusesIsNotAskedAgain() async {
        watch.answers = [.refused]
        focus(1)
        await rig.app.cueWork?.value
        #expect(!rig.app.isReadyToDictate && rig.mac.placeLooks == 0 && watch.apps.count == 1)
    }

    /// The cue of the app before goes, and the attempts for it end.
    @Test func anotherAppInFrontBeginsAnew() async {
        focus(1)
        watch.answers = [.notYet]
        rig.pauses.isHeld = true
        bring(11)
        #expect(!rig.app.isReadyToDictate)
        await rig.wait { rig.pauses.isWaiting }
        let old = rig.app.cueWork
        watch.answers = [.attached]
        bring(12)
        #expect(rig.app.isReadyToDictate)
        rig.pauses.release()
        await old?.value
        #expect(watch.apps == [10, 11, 12] && rig.app.watchedApp == 12)
        rig.app.appEnded(12)
        #expect(!rig.app.isReadyToDictate && rig.app.watchedApp == nil)
    }

    /// A freshly started Codex or Chrome, without a dictation before.
    @Test func aHiddenFieldIsAskedForOnceInEachLaunch() async {
        rig.mac.kind = .chromium
        rig.mac.hidden = 1
        focus(nil)
        #expect(!rig.app.isReadyToDictate)
        await rig.app.cueWork?.value
        #expect(rig.app.isReadyToDictate && rig.mac.switches == [.manual, .readRole] && rig.mac.switchLimits == [0.2, 0.2])
        rig.mac.hidden = nil
        focus(nil)
        await rig.app.cueWork?.value
        #expect(!rig.app.isReadyToDictate && rig.mac.switches.count == 2, "the same app")
        rig.app.appEnded(10)
        focus(nil)
        await rig.app.cueWork?.value
        #expect(rig.mac.switches == [.manual, .readRole, .manual, .readRole], "a new launch, even with the same number")
    }

    @Test func anElectronAppIsAskedInItsOwnWay() async {
        rig.mac.hidden = 1
        focus(nil)
        await rig.app.cueWork?.value
        #expect(rig.app.isReadyToDictate && rig.mac.switches == [.manual])
    }

    /// The heavy switch can disturb the windows of an app, so it is only for a dictation.
    @Test func theCueNeverUsesTheHeavySwitch() async {
        rig.mac.kind = .chromium
        rig.mac.hidden = 1
        rig.mac.understood = .enhanced
        focus(nil)
        await rig.app.cueWork?.value
        #expect(!rig.app.isReadyToDictate && rig.mac.switches == [.manual, .readRole] && rig.mac.placeLooks == 4)
    }

    @Test func anAppIsNotAskedBeforeItTellsAboutItsFocus() async {
        rig.mac.kind = .chromium
        watch.answers = [.notYet]
        focus(nil)
        await rig.app.cueWork?.value
        #expect(rig.mac.switches.isEmpty)
    }

    /// Something was found, so nothing is hidden.
    @Test func aSecureOrReadOnlyFieldAsksForNothing() async {
        rig.mac.kind = .chromium
        rig.mac.fields[1]?.isSecure = true
        rig.mac.fields[2]?.isEditable = false
        for field in [1, 2] {
            focus(field)
            await rig.app.cueWork?.value
            #expect(!rig.app.isReadyToDictate && rig.mac.switches.isEmpty)
        }
    }

    @Test func theCueFollowsTheFocus() {
        #expect(!rig.app.isReadyToDictate, "nothing is known yet")
        focus(1)
        #expect(rig.app.isReadyToDictate)
        focus(nil)
        #expect(!rig.app.isReadyToDictate, "at once, without a wait")
        focus(2)
        #expect(rig.app.isReadyToDictate)
    }

    /// As macOS and Chromium name them. A slider has a value too, and a page can be selected but not changed.
    @Test func onlyAPlaceThatTakesTextCounts() {
        func accepts(_ role: String?, secure: Bool = false, value: Bool, selection: Bool) -> Bool {
            FocusedPlace(role: role, isSecure: secure, canSetValue: value, canSetSelection: selection).acceptsText
        }
        #expect(accepts("AXTextArea", value: true, selection: true), "a native field")
        #expect(accepts("AXTextField", value: true, selection: false), "a field of a browser")
        #expect(accepts("AXComboBox", value: true, selection: false))
        #expect(accepts("AXGroup", value: false, selection: true), "an editor that is no plain field")
        #expect(!accepts("AXTextField", secure: true, value: true, selection: true), "a password")
        #expect(!accepts("AXTextArea", value: false, selection: false), "read-only")
        #expect(!accepts("AXSlider", value: true, selection: false))
        #expect(!accepts("AXWebArea", value: false, selection: false))
        #expect(!accepts(nil, value: true, selection: false))
    }

    @Test func aSecureOrReadOnlyFieldStaysNeutral() {
        rig.mac.fields[1]?.isSecure = true
        focus(1)
        #expect(!rig.app.isReadyToDictate)
        rig.mac.fields[2]?.isEditable = false
        focus(2)
        #expect(!rig.app.isReadyToDictate)
    }

    /// Codex names its field some time after its window is in front, and need not tell.
    @Test func aFieldThatAppearsLateIsFound() async {
        rig.mac.placeLooksUntilShown = 2
        focus(1)
        #expect(!rig.app.isReadyToDictate)
        await rig.app.cueWork?.value
        #expect(rig.app.isReadyToDictate && rig.mac.placeLooks == 3)
    }

    @Test func theSearchForALateFieldEnds() async {
        focus(nil)
        await rig.app.cueWork?.value
        #expect(!rig.app.isReadyToDictate && rig.mac.placeLooks == 4)
    }

    /// A native app hides nothing, so it is not asked either.
    @Test func theCueReadsNoTextAndStartsNothing() async {
        rig.mac.kind = .other
        focus(1)
        focus(nil)
        await rig.app.cueWork?.value
        #expect(rig.mac.looks == 0 && rig.mac.switches.isEmpty && rig.mac.presses == 0)
        #expect(rig.microphone.starts == 0 && rig.permissions.asked == 0 && !rig.log.events.contains(.started))
        #expect(rig.app.phase == .idle && !rig.app.isFaceOpen)
    }

    @Test func itGoesWithTheStartAndDoesNotComeBackOld() async {
        focus(1)
        await rig.record()
        #expect(rig.app.phase == .recording && !rig.app.isReadyToDictate)
        await rig.optionW()
        #expect(rig.app.phase == .idle && !rig.app.isReadyToDictate, "not before a new look")
        rig.app.focusChanged()
        #expect(rig.app.isReadyToDictate)
        await rig.record()
        rig.app.focusChanged()
        #expect(!rig.app.isReadyToDictate, "the red edge is the only sign now")
    }

    /// The red edge follows the microphone, not the key.
    @Test func betweenTheKeyAndTheMicrophoneNoSignSaysSpeak() async {
        focus(1)
        rig.transcriber.beginHangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isBeginning }
        #expect(rig.app.phase == .starting && !rig.app.isReadyToDictate)
        rig.transcriber.releaseBegin()
        await rig.app.settle()
        #expect(rig.app.phase == .recording)
    }

    /// An app can begin to protect the keyboard without a change of the focus.
    @Test func aProtectedKeyboardHidesItUntilItEnds() {
        focus(1)
        rig.mac.isKeyboardProtected = true
        rig.app.refreshPermissions()
        #expect(!rig.app.isReadyToDictate)
        rig.mac.isKeyboardProtected = false
        rig.app.refreshPermissions()
        #expect(rig.app.isReadyToDictate)
    }

    @Test func withoutThePermissionsThereIsNoCue() {
        focus(1)
        rig.permissions.microphone = .denied
        #expect(!rig.app.isReadyToDictate)
        rig.permissions.microphone = .granted
        #expect(rig.app.isReadyToDictate)
        rig.permissions.accessibility = false
        rig.app.refreshPermissions()
        #expect(!rig.app.isReadyToDictate && !rig.app.wantsReadyCue)
    }

    @Test func anEngineThatCannotStartGivesNoCue() {
        focus(1)
        rig.app.model = .needsDownload(bytes: nil)
        #expect(!rig.app.isReadyToDictate)
        rig.app.model = .ready
        #expect(rig.app.isReadyToDictate)
    }

    @Test func nothingIsWatchedWhileMiniIsNotSeen() {
        rig.app.switchView(to: .full)
        focus(1)
        #expect(!rig.app.wantsReadyCue && !rig.app.isReadyToDictate && rig.mac.placeLooks == 0)
    }

    /// The cue is only a hint: a field that became a password field meanwhile gets nothing.
    @Test func theInsertionLooksAtTheFieldItself() async {
        focus(1)
        #expect(rig.app.isReadyToDictate)
        rig.mac.fields[1]?.isSecure = true
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.presses == 0 && rig.mac.fields[1]?.text == "")
    }

    @Test func voiceOverSaysWhatItMeans() { #expect(DictationController.readyWords == "Ready to dictate") }
}
