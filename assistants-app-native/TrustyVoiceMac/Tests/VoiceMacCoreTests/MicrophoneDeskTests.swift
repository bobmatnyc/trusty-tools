import Testing
@testable import VoiceMacCore

@MainActor struct MicrophoneDeskTests {
    @MainActor private final class Asked { var why: [TesterEnd] = [] }
    let rig = Rig()
    private let asked = Asked()

    private func take(_ tester: BetaTester = .conversation) -> Bool {
        rig.app.desk.take(tester) { [asked] in asked.why.append($0) }
    }

    @Test func oneHolderAtATime() {
        #expect(take() == true)
        #expect(take(.meeting) == false && take() == false)
        rig.app.desk.giveBack(.meeting)
        #expect(rig.app.desk.holder == .conversation, "only the holder gives it back")
        rig.app.desk.giveBack(.conversation)
        #expect(take(.meeting) == true)
    }

    @Test(arguments: [Phase.starting, .preparing, .recording, .transcribing, .inserting])
    func noTesterStartsInADictation(phase: Phase) {
        rig.app.phase = phase
        #expect(take() == false && rig.app.desk.holder == nil)
        rig.app.phase = .idle
        #expect(take() == true)
    }

    /// Esc makes the app idle at once, but the microphone takes a moment, also after a stop that was already closing it.
    @Test(arguments: [false, true]) func noTesterStartsBeforeTheMicrophoneIsClosed(isStopping: Bool) async {
        await rig.record()
        rig.microphone.nextStopHangs = true
        if isStopping {
            rig.keys.press(13, .option)
            await rig.wait { rig.microphone.isStopping }
        }
        rig.app.cancel()
        await rig.wait { rig.microphone.isStopping }
        await rig.letOthersRun()
        #expect(rig.app.phase == .idle)
        #expect(take() == false && rig.app.desk.holder == nil)
        rig.microphone.releaseStop()
        await rig.wait { !rig.app.isMicrophoneClosing }
        #expect(take() == true)
    }

    /// The shortcut asks the tester to end. Only the next press, after the microphone is free, starts a dictation.
    @Test func theShortcutNeverStartsADictationBesideATester() async {
        #expect(take() == true)
        await rig.optionW()
        #expect(asked.why == [.shortcut])
        #expect(rig.app.phase == .idle && rig.microphone.starts == 0)
        rig.app.desk.giveBack(.conversation)
        await rig.optionW()
        #expect(rig.app.phase == .recording && asked.why.count == 1)
    }

    @Test func eachEndOfFullSleepAndQuitAreTold() {
        rig.app.switchView(to: .full)
        #expect(take() == true)
        rig.app.setFullAway(true)
        rig.app.setFullAway(false)
        rig.app.switchView(to: .mini)
        rig.app.switchView(to: .full)
        rig.app.closeView()
        rig.app.interrupt()
        #expect(rig.app.prepareToQuit())
        #expect(asked.why == [.fullAway, .fullClosed, .fullClosed, .asleep, .quit])
    }

    /// The session with the assistant must end then too.
    @Test func sleepAndAClosedFullAreToldWithoutATester() async {
        rig.app.switchView(to: .full)
        rig.app.desk.onEnd = { [asked] in asked.why.append($0) }
        rig.app.closeView()
        rig.app.interrupt()
        #expect(asked.why == [.fullClosed, .asleep])
        await rig.record()
        #expect(rig.app.phase == .recording && rig.app.desk.holder == nil)
        rig.app.interrupt()
        #expect(asked.why == [.fullClosed, .asleep, .asleep], "a dictation does not hide it")
    }

    /// Work on an opened recording with Apple's recognition waits for a conversation, which uses it with every dictation engine.
    @Test func aConversationClaimsApplesRecognition() {
        rig.app.chooseEngine(.parakeet)
        #expect(take(.meeting) == true && !rig.app.usesAppleSpeech)
        rig.app.desk.giveBack(.meeting)
        #expect(take(.conversation) == true && rig.app.usesAppleSpeech)
        rig.app.desk.giveBack(.conversation)
        #expect(!rig.app.usesAppleSpeech)
    }

    @Test func anOpenMicrophoneIsAlwaysShown() {
        rig.app.switchView(to: .full)
        #expect(rig.app.menuSign == .none && !rig.app.isMicrophoneOpen)
        #expect(take(.meeting) == true)
        for isAway in [false, true] {
            rig.app.setFullAway(isAway)
            #expect(rig.app.menuSign == .recording && rig.app.isMicrophoneOpen)
        }
        #expect(rig.app.statusWord == "Meeting" && rig.app.mainButton == .busy)
        rig.app.desk.giveBack(.meeting)
        #expect(rig.app.menuSign == .none && rig.app.mainButton == .start && rig.app.statusWord == "Ready")
    }
}
