import SoundScope
import Testing
@testable import VoiceMacCore

/// A window that nobody sees draws nothing.
@MainActor struct WindowSightTests {
    @Test func aWindowCountsAsVisibleOnlyUntilItWasSeen() {
        var sight = WindowSight()
        let answers = [false, false, true, false, false, true, false].map { sight.isVisible(reported: $0) }
        #expect(answers == [true, true, true, false, false, true, false])
    }

    /// The hidden window of the other view may never have been seen, so the controller has to say it.
    @Test(arguments: [ViewMode.mini, .full]) func onlyTheViewOnTheScreenDraws(view: ViewMode) async {
        let rig = Rig()
        rig.app.switchView(to: view)
        await rig.record()
        #expect(rig.app.showsBand(isRound: true) == (view == .mini) && rig.app.showsBand(isRound: false) == (view == .full))
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        #expect(rig.app.band != .idle, "the lines after the stop too")
        #expect(rig.app.showsBand(isRound: true) == (view == .mini) && rig.app.showsBand(isRound: false) == (view == .full))
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.isPasting)
        #expect(rig.app.showsBand(isRound: true) == (view == .mini) && rig.app.showsBand(isRound: false) == (view == .full))
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.showsBand(isRound: true) == (view == .mini) && rig.app.showsBand(isRound: false) == (view == .full))
        rig.app.closeView()
        #expect(!rig.app.showsBand(isRound: true) && !rig.app.showsBand(isRound: false))
    }
}
