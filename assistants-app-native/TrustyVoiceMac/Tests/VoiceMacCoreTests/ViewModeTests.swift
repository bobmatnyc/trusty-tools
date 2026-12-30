import Foundation
import Testing
@testable import VoiceMacCore

@MainActor struct ViewModeTests {
    let rig = Rig()

    private func session() -> [String] {
        ["\(rig.app.phase)", "\(rig.app.engine)", "\(rig.app.shortcut)", "\(String(describing: rig.app.draft))",
         "\(rig.app.history.entries.map(\.text))", "\(rig.app.recordingStart)", "\(rig.app.isHistoryOpen)"]
    }

    @Test func aSwitchWhileRecordingChangesNothingAndTheTextGoesToItsField() async {
        await rig.record()
        let before = session()
        for mode in [ViewMode.full, .mini, .full] {
            rig.app.switchView()
            #expect(rig.app.viewMode == mode)
            #expect(session() == before)
            #expect(rig.microphone.isOpen && rig.microphone.starts == 1)
        }
        #expect(rig.keys.keys[.toggle] != nil && rig.keys.keys[.cancel] != nil)
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
        #expect(rig.mac.presses == 1)
        #expect(rig.app.isFullVisible)
    }

    @Test func aSwitchWhileIdleKeepsTheDraftAndTheTexts() async {
        await rig.record()
        await rig.optionW()
        rig.app.editShortcut()
        rig.app.toggleDraftModifier(.shift)
        let before = session()
        rig.app.switchView()
        rig.app.switchView()
        #expect(session() == before)
        #expect(rig.app.draft != nil)
        #expect(rig.keys.keys[.toggle] == nil, "still no shortcut while it is edited")
    }

    /// Full came to the front during the recording: `app` 99 is this app.
    @Test func withFullInFrontTheTextIsKeptAndNotInserted() async {
        await rig.record()
        rig.app.switchView()
        rig.mac.app = 99
        rig.mac.kind = .own
        rig.mac.focused = nil
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved))
        #expect(rig.mac.presses == 0)
        #expect(rig.mac.hasOldClipboard)
        #expect(rig.app.history.entries.map(\.text) == ["secret words"])
        rig.app.switchView()
        #expect(rig.app.phase == .held("secret words", .focusMoved), "a switch does not lose it")
        #expect(rig.app.heldPlace == .mini && !rig.app.isDetailVisible)
    }

    @Test func backInTheFieldTheTextGoesIn() async {
        await rig.record()
        await rig.letOthersRun()
        rig.app.switchView()
        rig.mac.focused = nil
        rig.app.switchView()
        rig.mac.focused = 1
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
    }

    @Test func oneViewAtATimeAndNoRecordingUnseen() async {
        #expect(rig.app.isMiniVisible && !rig.app.isFullVisible)
        rig.app.switchView()
        #expect(!rig.app.isMiniVisible && rig.app.isFullVisible && !rig.app.isDetailVisible)
        rig.app.closeView()
        #expect(!rig.app.isMiniVisible && !rig.app.isFullVisible)
        await rig.record()
        #expect(rig.app.isMiniVisible && !rig.app.isFullVisible)
        #expect(!rig.app.isDetailVisible, "the face alone shows a recording")
        await rig.optionW()
        #expect(!rig.app.isMiniVisible)
        rig.app.openPane()
        #expect(rig.app.isFullVisible, "the view that the user used last")
    }

    private var isOne: Bool { rig.app.isMiniVisible != rig.app.isFullVisible }

    /// What the user does with Full open: nothing, or they go to another app or its field.
    enum Leaving: CaseIterable { case stays, clicksAnotherApp, commandTab, anotherSpace, spotlight }

    private func leave(_ way: Leaving) {
        switch way {
        case .stays: break
        case .clicksAnotherApp:
            rig.mac.app = 11
            rig.mac.focused = 2
            rig.mac.inputCount += 1
        case .commandTab: rig.mac.app = 12
        case .anotherSpace: rig.mac.focused = nil
        case .spotlight: rig.mac.kind = .own
        }
    }

    private func fullIsThere() -> Bool {
        rig.app.isFullOpen && rig.app.isFullVisible && !rig.app.isMiniVisible && rig.store.viewMode == .full
            && Rig(store: rig.store).app.isFullVisible
    }

    /// Full stays big until the user closes it. And the window is not asked to come to the front.
    @Test(arguments: Leaving.allCases) func fullStaysWhateverIsInFront(way: Leaving) async {
        rig.app.switchView()
        let requests = rig.app.fullRequests
        leave(way)
        #expect(fullIsThere(), "nothing runs")
        await rig.record()
        #expect(rig.app.phase == .recording && fullIsThere())
        await rig.optionW()
        #expect(fullIsThere(), "after it")
        #expect(rig.app.fullRequests == requests)
    }

    @Test(arguments: Leaving.allCases) func fullStaysWhenTheUserLeavesInARecording(way: Leaving) async {
        rig.app.switchView()
        await rig.record()
        let requests = rig.app.fullRequests
        leave(way)
        #expect(rig.app.phase == .recording && fullIsThere())
        await rig.optionW()
        #expect(fullIsThere())
        #expect(rig.app.fullRequests == requests)
    }

    @Test func theTextGoesIntoItsFieldWithFullOpen() async {
        rig.app.switchView()
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words" && rig.mac.presses == 1)
        #expect(rig.app.phase == .idle && fullIsThere())
    }

    /// Into the Dock, "Hide" or "Hide Others": the window tells only that it is away.
    @Test func whileFullIsAwayMiniShowsTheDictationAndOnlyThat() async {
        rig.app.switchView()
        rig.app.setFullAway(true)
        #expect(!rig.app.isMiniVisible && !rig.app.isFullVisible && rig.app.isFullOpen)
        await rig.record()
        #expect(rig.app.isMiniVisible && !rig.app.isFullVisible)
        rig.app.closeView()
        #expect(rig.app.isFullOpen, "Close in this Mini does not close Full")
        await rig.optionW()
        #expect(!rig.app.isMiniVisible && !rig.app.isFullVisible && rig.app.isFullOpen)
        #expect(rig.store.viewMode == .full)
        rig.app.setFullAway(false)
        #expect(fullIsThere())
    }

    @Test func putAwayAndBackInARecording() async {
        rig.app.switchView()
        await rig.record()
        for _ in 0..<3 {
            rig.app.setFullAway(true)
            #expect(rig.app.isMiniVisible && !rig.app.isFullVisible)
            rig.app.setFullAway(false)
            #expect(fullIsThere())
        }
        #expect(rig.app.phase == .recording && rig.microphone.isOpen && rig.microphone.starts == 1)
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
    }

    /// The click on the Dock icon.
    @Test(arguments: [false, true]) func theDockBringsFullBackAndCutsNothing(isAway: Bool) async {
        #expect(!rig.app.bringFullBack(), "Mini has nothing to bring back")
        rig.app.switchView()
        await rig.record()
        rig.app.setFullAway(isAway)
        let requests = rig.app.fullRequests, start = rig.app.recordingStart
        #expect(rig.app.bringFullBack())
        #expect(rig.app.fullRequests == requests + 1 && fullIsThere())
        #expect(rig.app.phase == .recording && rig.microphone.isOpen && rig.app.recordingStart == start)
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
    }

    /// Mini and closed windows need no mark: there the face shows the dictation.
    @Test func theMenuShowsARecordingAndEachEndClearsIt() async {
        await rig.record()
        #expect(rig.app.menuSign == .none, "Mini")
        await rig.escape()
        rig.app.switchView()
        #expect(rig.app.menuSign == .none)
        let ends: [@MainActor () async -> Void] = [
            { await rig.optionW() }, { await rig.escape() }, { rig.app.cancel() }, { rig.app.switchView(to: .mini) },
            { rig.app.closeView() }, { rig.app.setFullAway(true) }
        ]
        for (index, end) in ends.enumerated() {
            rig.app.switchView(to: .full)
            if rig.app.phase == .idle { await rig.record() }
            #expect(rig.app.menuSign == .recording, "before end \(index)")
            await end()
            await rig.app.settle()
            #expect(rig.app.menuSign == .none, "after end \(index)")
        }
        rig.app.switchView(to: .full)
        await rig.escape()
        #expect(rig.app.menuSign == .none)
    }

    /// Another window can cover Full, so the menu bar says that a text waits.
    @Test func theMenuShowsKeptTextAndMessages() async {
        rig.app.switchView()
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .noField) && fullIsThere())
        #expect(rig.app.menuSign == .message)
        rig.app.dismiss()
        #expect(rig.app.menuSign == .none)
        rig.microphone.fails = true
        await rig.record()
        #expect(rig.app.phase == .notice(.microphoneFailed) && rig.app.menuSign == .message)
        rig.app.dismiss()
        #expect(rig.app.menuSign == .none)
    }

    private func fullIs(inDock: Bool = false, hidden: Bool = false, onThisSpace: Bool = true, hasKeyboard: Bool = false) {
        rig.app.fullIs(inDock: inDock, hidden: hidden, onThisSpace: onThisSpace, hasKeyboard: hasKeyboard)
    }

    /// The user dictates into an app that fills the screen: there is no menu bar with a red point.
    @Test func withFullOnAnotherSpaceMiniShowsTheDictation() async {
        rig.app.switchView()
        let requests = rig.app.fullRequests
        fullIs(onThisSpace: false)
        #expect(!rig.app.isMiniVisible && rig.app.isFullOpen, "nothing runs")
        await rig.record()
        #expect(rig.app.isMiniVisible && !rig.app.isFullVisible)
        fullIs()
        #expect(fullIsThere(), "The user looks at the Space of Full")
        fullIs(onThisSpace: false)
        #expect(rig.app.isMiniVisible && !rig.app.isFullVisible)
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
        #expect(!rig.app.isMiniVisible && rig.app.isFullOpen && rig.store.viewMode == .full)
        #expect(rig.app.fullRequests == requests, "nothing pulls Full")
        #expect(rig.app.isOrdinaryApp(now: true))
    }

    /// The user asks for Full, which comes to their Space. A message from before it came is corrected by the next look.
    @Test func aLateMessageDoesNotKeepFullAway() async {
        rig.app.switchView()
        await rig.record()
        fullIs(onThisSpace: false)
        #expect(rig.app.isMiniVisible)
        #expect(rig.app.bringFullBack() && rig.app.isFullVisible)
        fullIs(onThisSpace: false)
        fullIs()
        #expect(fullIsThere())
    }

    @Test func aLookAtAnotherSpaceDoesNotEndTheEdit() {
        rig.app.switchView()
        rig.app.editShortcut()
        fullIs(onThisSpace: false, hasKeyboard: true)
        #expect(rig.app.draft != nil && rig.app.isEditedInFull && !rig.app.isMiniVisible)
        fullIs(hasKeyboard: true)
        #expect(rig.app.draft != nil && fullIsThere())
        fullIs(onThisSpace: false)
        #expect(rig.app.draft == nil && !rig.app.isMiniVisible, "another app has the keyboard")
    }

    /// The shortcut button of the Mini that stands in for Full.
    @Test(arguments: [false, true]) func anEditInMiniDoesNotPullFull(isInDock: Bool) async {
        rig.app.switchView()
        fullIs(inDock: isInDock, onThisSpace: isInDock)
        await rig.record()
        let requests = rig.app.fullRequests
        rig.app.editShortcut()
        #expect(rig.app.draft != nil && !rig.app.isEditedInFull)
        #expect(rig.app.isMiniVisible && rig.app.isDetailVisible && rig.app.fullRequests == requests)
        rig.app.switchView()
        #expect(rig.app.isEditedInFull && fullIsThere(), "The user goes on in Full")
    }

    @Test func anEditOfTheShortcutEndsWhenFullGoesAway() async {
        rig.app.switchView()
        rig.app.editShortcut()
        rig.app.setFullAway(true)
        #expect(rig.app.draft == nil && !rig.app.isMiniVisible)
    }

    @Test func keptTextAndMessagesAreSeenInTheOneView() async {
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .noField))
        #expect(isOne && rig.app.heldPlace == .mini && !rig.app.isDetailVisible)
        rig.app.toggle()
        #expect(rig.app.isBlockedByHeldText && rig.app.heldPlace == .mini && !rig.app.isDetailVisible)
        #expect(!rig.app.prepareToQuit() && rig.app.heldPlace == .mini && !rig.app.isDetailVisible)
        // Full shows them itself.
        rig.app.switchView()
        #expect(rig.app.isFullVisible && isOne && !rig.app.isDetailVisible)
        rig.app.setFullAway(true)
        #expect(isOne && rig.app.heldPlace == .mini && !rig.app.isDetailVisible, "Full is in the Dock")
        rig.app.setFullAway(false)
        rig.app.dismiss()
        rig.microphone.fails = true
        await rig.record()
        #expect(rig.app.phase == .notice(.microphoneFailed))
        #expect(rig.app.isFullVisible && isOne && !rig.app.isDetailVisible)
    }

    /// The first view of a new start, also after a crash in a recording.
    @Test(arguments: [ViewMode.mini, .full]) func oneViewIsOpenAtTheStart(mode: ViewMode) async {
        rig.store.viewMode = mode
        let app = Rig(store: rig.store).app
        #expect(app.isMiniVisible == (mode == .mini) && app.isFullVisible == (mode == .full))
    }

    @Test func afterTheRedButtonOneClickOpensFull() async {
        rig.app.switchView()
        rig.app.closeView()
        await rig.record()
        #expect(rig.app.isMiniVisible)
        rig.app.switchView()
        #expect(rig.app.isFullVisible)
        rig.app.switchView()
        #expect(!rig.app.isFullVisible && rig.app.isMiniVisible)
    }

    @Test func pastTextsOpenedInARecordingOpenTheirView() async {
        rig.app.switchView()
        rig.app.closeView()
        await rig.record()
        #expect(rig.app.isMiniVisible && isOne)
        rig.app.openHistory()
        #expect(rig.app.isFullVisible && isOne && rig.app.section == .history)
        #expect(rig.app.phase == .recording && rig.microphone.isOpen)
    }

    /// Each one brings the open window to the front once; the engine button of the face does not.
    @Test func onlyAWishForFullBringsItToTheFront() {
        rig.app.openHistory()
        #expect(rig.app.fullRequests == 0, "Mini is open")
        rig.app.show(.file)
        rig.app.openHistory()
        rig.app.openPane()
        #expect(rig.app.fullRequests == 3)
        rig.app.toggleDetails()
        rig.app.toggleDetails()
        #expect(rig.app.fullRequests == 3)
    }

    @Test func theFaceIsFoldedOnlyWhileNothingHappens() async {
        #expect(!rig.app.isFaceOpen)
        await rig.record()
        #expect(rig.app.isFaceOpen)
        await rig.optionW()
        #expect(rig.app.phase == .idle && !rig.app.isFaceOpen)
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .noField) && rig.app.isFaceOpen, "kept text as before")
        rig.app.dismiss()
        #expect(!rig.app.isFaceOpen)
    }

    /// The face opens because the dictation has started, not the other way round: with every pause of the app held, and no
    /// window there at all, the microphone is on after the press.
    @Test func theMicrophoneDoesNotWaitForTheFace() async {
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        #expect(rig.app.isFaceOpen, "in the same moment")
        await rig.app.settle()
        #expect(rig.microphone.isOpen && rig.app.phase == .recording)
        rig.pauses.release()
    }

    @Test func theFaceStaysAfterADictation() async {
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .idle)
        #expect(rig.app.isMiniVisible && !rig.app.isDetailVisible)
        #expect(rig.app.canChooseEngine)
    }

    @Test func thePartsOfFullAreReachable() {
        rig.app.show(.file)
        #expect(rig.app.isFullVisible && rig.app.section == .file)
        rig.app.openHistory()
        #expect(rig.app.isFullVisible && rig.app.section == .history)
        rig.app.show(.words)
        #expect(rig.app.isFullVisible && rig.app.section == .words)
        #expect(Set(FullSection.allCases.map(\.name)).count == 5)
    }

    @Test func theViewIsReadBack() throws {
        rig.app.switchView()
        #expect(Rig(store: rig.store).app.isFullVisible)
        let name = "ViewModeTests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        #expect(DefaultsStore(defaults).viewMode == .mini)
        DefaultsStore(defaults).viewMode = .full
        #expect(DefaultsStore(defaults).viewMode == .full)
    }

    @Test func theMainButtonAndCancelFollowThePhase() async {
        #expect(rig.app.mainButton == .start && !rig.app.canCancel)
        await rig.record()
        #expect(rig.app.mainButton == .stop && rig.app.canCancel)
        #expect(rig.app.statusWord == "Recording")
        #expect(abs(rig.app.recordingStart.timeIntervalSinceNow) < 60)
        rig.app.editShortcut()
        #expect(rig.app.mainButton == .busy)
        rig.app.cancelDraft()
        await rig.escape()
        #expect(rig.app.mainButton == .start && !rig.app.canCancel)
    }

    @Test func theTimeIsShort() {
        #expect([-1, 0, 7.9, 754, 3_723, .nan].map(elapsedText) == ["0:00", "0:00", "0:07", "12:34", "1:02:03", "0:00"])
    }
}

@MainActor struct FacePlaceTests {
    let screen = CGRect(x: 0, y: 0, width: 1_440, height: 900)
    let size = CGSize(width: 380, height: 300)
    private func face(_ x: Double, _ y: Double) -> CGRect { CGRect(x: x, y: y, width: 264, height: 264) }

    @Test func cornersAreNotOnTheFace() {
        let square = CGSize(width: 264, height: 264)
        #expect(FacePlace.isOnFace(CGPoint(x: 132, y: 132), in: square))
        #expect(FacePlace.isOnFace(CGPoint(x: 1, y: 132), in: square))
        for corner in [CGPoint(x: 4, y: 4), CGPoint(x: 260, y: 4), CGPoint(x: 4, y: 260), CGPoint(x: 260, y: 260)] {
            #expect(!FacePlace.isOnFace(corner, in: square))
        }
    }

    /// The window itself ends in the middle then, so clicks above it never reach this app.
    @Test func theFoldedWindowIsOnlyTheLowerHalf() {
        let folded = FacePlace.window(isOpen: false, at: CGRect(x: 600, y: 300, width: 288, height: 288), in: screen)
        #expect(folded == CGRect(x: 600, y: 300, width: 288, height: 144))
        #expect(FacePlace.window(isOpen: true, at: folded, in: screen) == CGRect(x: 600, y: 300, width: 288, height: 288))
    }

    @Test(arguments: [(600.0, 756.0), (-200, 300), (1_400, 300), (600, -100), (1_400, 880)])
    func theOpenFaceIsOnTheScreen(x: Double, y: Double) {
        let open = FacePlace.window(isOpen: true, at: CGRect(x: x, y: y, width: 288, height: 144), in: screen)
        #expect(screen.contains(open) && open.size == CGSize(width: 288, height: 288))
    }

    @Test func theFoldedFaceTakesNoClickInItsUpperHalf() {
        let square = CGSize(width: 288, height: 288)
        for x in stride(from: 0.0, through: 288, by: 12) {
            for y in stride(from: 0.0, to: 144, by: 12) {
                #expect(!FacePlace.isOnFace(CGPoint(x: x, y: y), in: square, isOpen: false))
            }
        }
        for control in [FaceLayout.main] + (0..<FaceLayout.smallCount).map(FaceLayout.small) {
            let middle = CGPoint(x: control.midX + 144, y: control.midY + 144)
            #expect(FacePlace.isOnFace(middle, in: square, isOpen: false), "all buttons work")
        }
    }

    @Test(arguments: [(600.0, 500.0), (600, 80), (600, 318), (0, 318), (1_176, 318), (-100, 636), (1_300, 0)])
    func thePaneIsOnTheScreenAndNotOnTheFace(x: Double, y: Double) {
        let pane = FacePlace.pane(size, at: face(x, y), in: screen)
        #expect(screen.contains(pane))
        #expect(!pane.intersects(face(x, y)))
    }

    /// Folded: up out of the flat edge, with its middle over the button it came from. Never over the face.
    @Test(arguments: [(600.0, 300.0), (600, 700), (0, 300), (1_152, 0)])
    func aPanelComesOutAtItsButton(x: Double, y: Double) {
        let face = CGRect(x: x, y: y, width: 288, height: 144)
        for index in 0..<FaceLayout.smallCount {
            let button = face.midX + FaceLayout.small(index).midX
            let pane = FacePlace.pane(size, at: face, in: screen, button: button, isAbove: true)
            #expect(screen.contains(pane) && !pane.intersects(face))
            if x == 600 { #expect(abs(pane.midX - button) < 0.001) }
            #expect(pane.minY > face.maxY || y == 700, "above, when there is room")
            let start = FacePlace.slideStart(pane, at: face)
            #expect(start.size == pane.size && start != pane)
            #expect(hypot(start.midX - face.midX, start.midY - face.midY) < hypot(pane.midX - face.midX, pane.midY - face.midY))
        }
    }

    @Test func thePanelNamesItsButton() {
        let rig = Rig()
        #expect(rig.app.panelButton == nil)
        rig.app.toggleDetails()
        #expect(rig.app.panelButton == .engine)
        rig.app.toggleHistory()
        #expect(rig.app.panelButton == .history)
        rig.app.editShortcut()
        #expect(rig.app.panelButton == .shortcut)
    }

    @Test func aTallPaneGoesBesideTheFace() {
        let tall = CGSize(width: 380, height: 700)
        for x in [100.0, 1_100] {
            let pane = FacePlace.pane(tall, at: face(x, 300), in: screen)
            #expect(screen.contains(pane) && !pane.intersects(face(x, 300)))
        }
    }
}
