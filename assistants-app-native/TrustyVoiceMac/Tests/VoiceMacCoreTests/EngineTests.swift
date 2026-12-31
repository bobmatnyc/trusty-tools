import Foundation
import Testing
@testable import VoiceMacCore

@MainActor struct EngineTests {
    let rig = Rig()
    private static let size: Int64 = 464_413_247

    /// Parakeet in the given state, chosen in the pane.
    private func chooseParakeet(_ state: SpeechModel = .ready) async { await choose(.parakeet, state) }

    private func choose(_ engine: EngineID, _ state: SpeechModel = .ready) async {
        if engine != .apple { rig.fake(engine).removableBytes = Self.size }
        rig.fake(engine).state = state
        rig.app.chooseEngine(engine)
        await rig.app.settle()
    }

    @Test func appleIsTheDefaultAndTheChoiceIsKept() async {
        #expect(rig.app.engine == .apple)
        await chooseParakeet()
        #expect(rig.app.engine == .parakeet)
        #expect(Rig(store: rig.store).app.engine == .parakeet)
    }

    /// The pane came up by itself only while the engine was locked, and nothing said so.
    @Test func aLockedEngineSaysWhyAndIsFreeAfterwards() async {
        #expect(rig.app.engineLockLine == nil)
        await rig.record()
        #expect(rig.app.engineLockLine?.contains("when this dictation has ended. It uses Apple") == true)
        rig.app.chooseEngine(.parakeet)
        #expect(rig.app.engine == .apple)
        await rig.optionW()
        #expect(rig.app.phase == .idle)
        #expect(rig.app.engineLockLine == nil)
        rig.app.chooseEngine(.parakeet)
        #expect(rig.app.engine == .parakeet)
        #expect(Rig(store: rig.store).app.engine == .parakeet)
    }

    @Test func theEngineIsReadBack() throws {
        let name = "EngineTests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        #expect(DefaultsStore(defaults).engine == .apple)
        DefaultsStore(defaults).engine = .parakeet
        #expect(DefaultsStore(defaults).engine == .parakeet)
        // A newer build may have saved an engine that this one does not know.
        defaults.set("other", forKey: "engine")
        #expect(DefaultsStore(defaults).engine == .apple)
    }

    @Test func theEngineCannotChangeDuringADictation() async {
        await rig.record()
        rig.app.chooseEngine(.parakeet)
        #expect(rig.app.engine == .apple)
        rig.transcriber.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isFinishing }
        rig.app.chooseEngine(.parakeet)
        #expect(rig.app.engine == .apple)
        rig.transcriber.releaseFinish()
        await rig.app.settle()
        #expect(rig.mac.fields[1]?.text == "secret words")
        rig.app.chooseEngine(.parakeet)
        #expect(rig.app.engine == .parakeet)
    }

    /// Work on a file with Apple's recognition waits exactly this long.
    @Test func aDictationWithAppleClaimsApplesRecognition() async {
        #expect(!rig.app.usesAppleSpeech)
        await rig.record()
        #expect(rig.app.usesAppleSpeech)
        rig.transcriber.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { rig.transcriber.isFinishing }
        #expect(rig.app.usesAppleSpeech)
        rig.transcriber.releaseFinish()
        await rig.app.settle()
        #expect(!rig.app.usesAppleSpeech)
        await chooseParakeet()
        await rig.record()
        #expect(rig.app.phase == .recording)
        #expect(!rig.app.usesAppleSpeech)
    }

    @Test(arguments: EngineID.allCases) func nothingIsDownloadedWithoutAClick(engine: EngineID) async {
        let fake = rig.fake(engine)
        fake.state = .needsDownload(bytes: Self.size)
        rig.app.chooseEngine(engine)
        await rig.app.settle()
        await rig.record()
        #expect(rig.app.phase == .notice(.notReady))
        #expect(rig.microphone.starts == 0)
        #expect(fake.downloads == 0)
        rig.app.downloadModel()
        await rig.app.downloadWork?.value
        #expect(fake.downloads == 1)
        #expect(rig.app.phase == .notice(.modelReady))
        await rig.record()
        #expect(rig.app.phase == .recording)
    }

    @Test func theButtonShowsTheSize() {
        #expect(SpeechModel.needsDownload(bytes: Self.size).offer(for: .parakeet)?.button == "Download 464 MB")
        #expect(SpeechModel.needsDownload(bytes: nil).offer(for: .apple)?.line.contains("does not tell the size") == true)
        #expect(SpeechModel.ready.offer(for: .parakeet) == nil)
        #expect(SpeechModel.needsDownload(bytes: 1).offer(for: .parakeet)?.line.contains("English only") == true)
        #expect(SpeechModel.needsDownload(bytes: 1).offer(for: .whisper)?.line.contains("English only") == false)
    }

    @Test func aDownloadShowsProgressAndCanBeCancelledAndRepeated() async {
        await chooseParakeet(.needsDownload(bytes: Self.size))
        rig.parakeet.downloadHangs = true
        rig.app.downloadModel()
        await rig.wait { rig.app.download?.fraction == 0.5 }
        #expect(rig.app.download == ModelDownload(engine: .parakeet, fraction: 0.5))
        rig.app.cancelDownload()
        #expect(rig.app.download == nil)
        rig.parakeet.releaseModel()
        await rig.letOthersRun()
        #expect(rig.app.model == .needsDownload(bytes: Self.size))
        #expect(rig.app.engineProblem == nil)
        rig.app.downloadModel()
        await rig.app.downloadWork?.value
        #expect(rig.app.model == .ready)
    }

    @Test func aFailedDownloadIsSaidAndCanBeRepeated() async {
        await chooseParakeet(.needsDownload(bytes: Self.size))
        rig.app.dismiss()
        rig.parakeet.downloadFails = true
        rig.app.downloadModel()
        await rig.app.downloadWork?.value
        #expect(rig.app.engineProblem == EngineProblem(engine: .parakeet, kind: .downloadFailed))
        #expect(rig.app.isPaneVisible)
        #expect(rig.app.model == .needsDownload(bytes: Self.size))
        rig.parakeet.downloadFails = false
        rig.app.downloadModel()
        await rig.app.downloadWork?.value
        #expect(rig.app.engineProblem == nil)
        #expect(rig.app.model == .ready)
    }

    @Test func appleWorksWhileParakeetIsDownloaded() async {
        await chooseParakeet(.needsDownload(bytes: Self.size))
        rig.parakeet.downloadHangs = true
        rig.app.downloadModel()
        await rig.wait { rig.parakeet.downloads == 1 }
        rig.app.chooseEngine(.apple)
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
        #expect(rig.app.download != nil)
        rig.parakeet.releaseModel()
        await rig.app.downloadWork?.value
        #expect(rig.app.download == nil)
        #expect(rig.app.engine == .apple)
    }

    @Test(arguments: [SpeechModel.needsDownload(bytes: 1), .needsPreparing, .ready])
    func aFailingEngineIsSaidAndNeverReplaced(state: SpeechModel) async {
        rig.parakeet.prepareError = FakeError()
        rig.parakeet.beginFails = true
        await chooseParakeet(state)
        await rig.record()
        #expect(rig.app.phase == .notice(state == .ready ? .recognitionFailed : .notReady))
        #expect(!rig.microphone.isOpen)
        #expect(rig.app.engine == .parakeet)
        #expect(rig.store.engine == .parakeet)
        #expect(rig.transcriber.active == nil)
        if state == .needsPreparing {
            #expect(rig.app.engineProblem == EngineProblem(engine: .parakeet, kind: .prepareFailed))
        }
    }

    @Test func aRecordingStartsOnlyWithAPreparedEngine() async {
        rig.parakeet.prepareHangs = true
        rig.parakeet.state = .needsPreparing
        rig.app.chooseEngine(.parakeet)
        await rig.wait { rig.app.isPreparing }
        #expect(rig.app.isPreparing)
        rig.keys.press(13, .option)
        await rig.wait { rig.app.phase == .preparing }
        #expect(rig.app.phase == .preparing)
        rig.app.cancel()
        #expect(rig.app.phase == .idle)
        rig.keys.press(13, .option)
        await rig.wait { rig.app.phase == .preparing }
        #expect(rig.microphone.starts == 0)
        rig.parakeet.releaseModel()
        await rig.app.settle()
        // The user starts again: the microphone does not open minutes after their key press.
        #expect(rig.app.phase == .notice(.modelReady))
        #expect(rig.microphone.starts == 0)
        #expect(!rig.app.isPreparing)
        await rig.record()
        #expect(rig.app.phase == .recording)
        #expect(rig.parakeet.active != nil)
    }

    @Test func sleepOrLockEndsTheWaitForTheEngine() async {
        rig.parakeet.prepareHangs = true
        rig.parakeet.state = .needsPreparing
        rig.app.chooseEngine(.parakeet)
        rig.keys.press(13, .option)
        await rig.wait { rig.app.phase == .preparing }
        rig.app.interrupt()
        #expect(rig.app.phase == .idle)
        rig.parakeet.releaseModel()
        await rig.app.settle()
        #expect(rig.app.phase == .idle)
        #expect(rig.microphone.starts == 0)
    }

    @Test(arguments: EngineID.allCases) func eachEntryShowsTheEngineAndTheTime(engine: EngineID) async throws {
        await choose(engine)
        let fake = rig.fake(engine)
        await rig.record()
        fake.hangs = true
        rig.keys.press(13, .option)
        await rig.wait { fake.isFinishing }
        try await Task.sleep(for: .milliseconds(60))
        fake.releaseFinish()
        await rig.app.settle()
        let entry = try #require(rig.app.history.entries.first)
        #expect(entry.engine == engine)
        #expect(entry.seconds >= 0.05)
        #expect(entry.detail.hasPrefix("\(engine.name), "))
    }

    @Test func aRemovalFreesTheModelAndKeepsTheChoice() async {
        await chooseParakeet()
        #expect(rig.app.removableBytes == Self.size)
        await rig.record()
        #expect(rig.app.removableBytes == nil)
        await rig.escape()
        rig.app.removeModel()
        await rig.app.settle()
        #expect(rig.app.model == .needsDownload(bytes: Self.size))
        #expect(rig.app.engine == .parakeet)
        #expect(rig.app.removableBytes == nil)
    }

    @Test func anotherEngineGetsTheMemoryBack() async {
        await chooseParakeet()
        rig.app.chooseEngine(.apple)
        await rig.app.settle()
        #expect(rig.parakeet.unloads == 1)
        #expect(rig.app.removableBytes == nil)
    }

    /// Single insertion, clipboard, moved focus, passwords and lock.
    @Test(arguments: EngineID.allCases) func theRulesHoldForEachEngine(engine: EngineID) async {
        await choose(engine)
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.presses == 1)
        #expect(rig.mac.fields[1]?.text == "secret words")
        #expect(rig.mac.hasOldClipboard)

        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved))
        rig.app.dismiss()

        rig.mac.fields[2]?.isSecure = true
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .secureField))
        #expect(rig.app.history.entries.count == 2)
        rig.app.dismiss()

        rig.mac.focused = 1
        await rig.record()
        rig.app.interrupt()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .stoppedEarly))
        #expect(rig.mac.presses == 1)
    }

    @Test func everyProblemSaysWhatToDo() {
        for kind in [EngineProblem.Kind.downloadFailed, .damaged, .prepareFailed, .removeFailed] {
            let line = EngineProblem(engine: .parakeet, kind: kind).line
            #expect(line.contains("Parakeet") && line.contains("again"))
        }
    }
}
