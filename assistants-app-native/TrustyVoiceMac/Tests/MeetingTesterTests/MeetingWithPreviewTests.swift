import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing
@testable import MeetingTester
@testable import VoiceMacCore

/// The recording comes first: whatever the preview does, the files, their end and the text after Stop are the same.
@MainActor struct MeetingWithPreviewTests {
    private let live = FakeLive()

    enum Preview: CaseIterable { case absent, runs, isHidden, isSlowToStart, neverReads, fails }

    @Test(arguments: Preview.allCases) func theFilesAndTheTextAfterStopAreTheSame(preview: Preview) async throws {
        let engine: PreviewEngine? = switch preview {
        case .absent: nil
        case .runs, .isHidden, .fails: live.engine
        case .neverReads: PreviewEngine(isHere: { true }, makeLoop: { DeafLoop() })
        case .isSlowToStart:
            PreviewEngine(isHere: {
                try? await Task.sleep(for: .seconds(60))
                return true
            }, makeLoop: live.engine.makeLoop)
        }
        let rig = Rig(live: engine)
        await rig.record()
        if [.runs, .isHidden, .fails].contains(preview) { await rig.wait { live.loops.count == 2 } }
        for second in 0..<20 {
            if second == 5, preview == .fails { live.me.fail(.engine(code: 28)) }
            if second == 5, preview == .isHidden { rig.recorder.preview.hideOrShow() }
            rig.hear(.me)
            if second.isMultiple(of: 3) { rig.hear(.others, level: 0.25) }
            rig.clock += 1
            await rig.recorder.tick()
            #expect(rig.recorder.phase == .recording(zoom))
        }
        await rig.stop()
        #expect(rig.recorder.message == .saved(.stopped, missing: []))
        let meeting = try #require(rig.recorder.meetings.first)
        #expect(meeting.seconds == 20 && meeting.end == .stopped)
        let samples: [[Int16]] = try MeetingTrack.allCases.map { track in
            try Data(contentsOf: MeetingStore.file(track, in: meeting.directory)).dropFirst(44).withUnsafeBytes { bytes in
                stride(from: 0, to: bytes.count, by: 32_000).map { bytes.loadUnaligned(fromByteOffset: $0 + 16_000, as: Int16.self) }
            }
        }
        let mine = [Int16](repeating: 16_383, count: 20)
        let theirs: [Int16] = (0..<20).map { $0.isMultiple(of: 3) ? 8_191 : 0 }
        #expect(samples[0] == mine && samples[1] == theirs)
        #expect(rig.texts.count == 1, "the text after Stop comes as before")
        let names = try FileManager.default.contentsOfDirectory(atPath: meeting.directory.path(percentEncoded: false))
        #expect(Set(names) == ["me.wav", "others.wav", "about.json"], "no word of the preview is on the disk")
    }

    @Test(arguments: [false, true]) func theFilesGetEachPieceFirst(isTaken: Bool) {
        var order: [String] = []
        let answer = MeetingTesterModel.give(sound(.me, 0, 0.1), toFiles: { _ in
            order.append("files")
            return isTaken
        }, thenPreview: { _ in order.append("preview") })
        #expect(order == ["files", "preview"] && answer == isTaken)
    }

    /// Two loops write files too. They give way before the recording has to.
    @Test func aFullDiskEndsThePreviewFirst() async {
        let rig = Rig(live: live.engine)
        await rig.record()
        await rig.wait { rig.recorder.preview.isRunning }
        rig.hear(.me)
        rig.clock += 1
        rig.space = 999_999_999
        await rig.recorder.tick()
        let running = live.loops.filter { $0.isRunning }
        #expect(rig.recorder.preview.hasStopped && running.isEmpty)
        #expect(rig.recorder.phase == .recording(zoom))
        await rig.stop()
    }

    /// From enough to too little within a second. What the preview gives back counts before the recording must end.
    @Test func theRecordingWaitsForTheSpaceOfThePreview() async {
        let rig = Rig(live: live.engine)
        await rig.record()
        await rig.wait { rig.recorder.preview.isRunning }
        rig.hear(.me)
        rig.clock += 1
        rig.space = 400_000_000
        await rig.recorder.tick()
        #expect(rig.recorder.phase == .recording(zoom))
        rig.clock += 5
        await rig.recorder.tick()
        await rig.recorder.settle()
        #expect(rig.recorder.message == .saved(.lowSpace, missing: [.others]), "it was not enough")
    }

    @Test(arguments: [TesterEnd.quit, .fullClosed, .asleep]) func theWordsGoWithTheRecording(why: TesterEnd) async {
        let rig = Rig(live: live.engine)
        await rig.record()
        await rig.wait { rig.recorder.preview.isRunning }
        rig.hear(.me)
        rig.clock += 1
        live.me.confirm("secret", provisional: "words")
        await rig.wait { rig.recorder.preview.lines.count == 1 }
        rig.desk.askToEnd(why)
        // Before anything else happens.
        let preview = rig.recorder.preview
        #expect(!rig.recorder.isPreviewShown && preview.lines.isEmpty && preview.rests.isEmpty)
        let cancels = live.loops.map { $0.cancels }, stops = live.loops.map { $0.stops }
        #expect(cancels == [1, 1] && stops == [0, 0], "no last pass over the whole meeting")
        await rig.recorder.settle()
        #expect(preview.lines.isEmpty)
    }

    /// Its line says that the recording goes on, so it needs one.
    @Test func nothingIsShownBeforeTheRecordingRuns() async {
        let rig = Rig(live: live.engine)
        rig.space = 1_300_000_000
        rig.capture.hangs = true
        await rig.ask()
        rig.recorder.confirm()
        await rig.wait { rig.capture.isStarting && rig.recorder.preview.hasStopped }
        #expect(rig.recorder.preview.hasStopped && !rig.recorder.isPreviewShown)
        rig.capture.release()
        await rig.wait { rig.recorder.isPreviewShown }
        #expect(rig.recorder.isPreviewShown)
        await rig.stop()
        #expect(!rig.recorder.isPreviewShown)
    }

    @Test(.timeLimit(.minutes(1))) func theLoopsGetBothTracksInStep() async throws {
        let rig = Rig(live: live.engine)
        await rig.record()
        await rig.wait { live.loops.count == 2 }
        rig.hear(.me, seconds: 4)
        rig.clock += 6
        await rig.recorder.tick()
        for loop in live.loops {
            var count = 0
            for await samples in try #require(loop.audio) {
                count += samples.count
                if count >= 64_000 { break }
            }
            #expect(count == 64_000)
        }
        await rig.stop()
    }

    @Test func aSecondRecordingStartsWithoutTheFirst() async {
        let rig = Rig(live: live.engine)
        await rig.record()
        await rig.wait { live.loops.count == 2 }
        live.me.fail(.modelMissing)
        await rig.wait { rig.recorder.preview.hasStopped }
        rig.hear(.me)
        rig.clock += 1
        await rig.stop()
        await rig.record()
        await rig.wait { live.loops.count == 4 }
        #expect(rig.recorder.preview.isRunning && !rig.recorder.preview.hasStopped)
        await rig.stop()
    }
}

/// A broken loop: it takes no sound, says nothing and cannot be stopped.
@MainActor private final class DeafLoop: RollingTranscriber {
    private var events: AsyncStream<TranscriptEvent>.Continuation?
    func start(_ audio: AsyncStream<[Float]>) -> AsyncStream<TranscriptEvent> {
        let (stream, events) = AsyncStream.makeStream(of: TranscriptEvent.self)
        self.events = events
        return stream
    }
    func stop() {}
    func cancel() {}
}
