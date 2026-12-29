import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing
@testable import MeetingTester

/// A model that is there or not, and the loops that were made with it.
@MainActor final class FakeLive {
    var isHere = true
    private(set) var loops: [FakeRollingTranscriber] = []
    var me: FakeRollingTranscriber { loops[0] }
    var others: FakeRollingTranscriber { loops[1] }

    var engine: PreviewEngine {
        PreviewEngine(isHere: { [self] in isHere }, makeLoop: { [self] in
            let loop = FakeRollingTranscriber()
            loops.append(loop)
            return loop
        })
    }
}

/// The files of the model are looked for until the test lets it go.
@MainActor private final class SlowLook {
    var isOpen = false
    private(set) var isAsked = false, hasAnswered = false

    func answer() async -> Bool {
        isAsked = true
        while !isOpen { try? await Task.sleep(for: .milliseconds(1)) }
        hasAnswered = true
        return true
    }
}

@MainActor struct MeetingPreviewTests {
    private let live = FakeLive()

    /// At most five seconds of real time, as `Rig.wait`.
    private func waitUntil(_ done: () -> Bool) async {
        for _ in 0..<5_000 where !done() { try? await Task.sleep(for: .milliseconds(1)) }
    }

    /// A recording with a preview that runs.
    private func running(_ app: MeetingApp = zoom) async -> Rig {
        let rig = Rig(live: live.engine)
        await rig.recorder.settle()
        rig.recorder.choose()
        await rig.wait { rig.recorder.phase == .choosing([zoom]) }
        rig.recorder.pick(app)
        rig.recorder.confirm()
        await rig.wait { rig.recorder.phase == .recording(app) && rig.recorder.preview.isRunning }
        return rig
    }

    @Test func bothTracksAreInOneOrderOfTimeWithTheirLabels() async {
        let rig = await running(), preview = rig.recorder.preview
        #expect(rig.recorder.isPreviewShown && preview.hasLabels)
        // The fakes give the times 0, 2, 4 and so on, in seconds.
        live.others.confirm("b", "d", "f")
        await rig.wait { preview.lines.count == 3 }
        live.me.confirm("a", "c", provisional: "open")
        await rig.wait { preview.lines.count == 5 }
        #expect(preview.lines.map(\.segment.text) == ["a", "b", "c", "d", "f"])
        #expect(preview.lines.map(\.track) == [.me, .others, .me, .others, .others])
        #expect(preview.lines.map(\.track.label) == ["You", "Others", "You", "Others", "Others"])
        #expect(Set(preview.lines.map(\.id)).count == 5)
        #expect(preview.rests.map(\.text) == ["open"])
        await rig.stop()
    }

    @Test func oneClickHidesTheWordsAndAnotherShowsThemAll() async {
        let rig = await running(), preview = rig.recorder.preview
        live.me.confirm("before", provisional: "open")
        await rig.wait { preview.lines.count == 1 }
        #expect(!preview.isHidden && preview.shownLines.count == 1 && preview.shownRests.count == 1, "in view at the start")
        preview.hideOrShow()
        #expect(preview.isHidden && preview.shownLines.isEmpty && preview.shownRests.isEmpty)
        #expect(rig.recorder.isPreviewShown, "the button stays")
        live.others.confirm("meanwhile")
        await rig.wait { preview.lines.count == 2 }
        #expect(preview.isHidden && preview.shownLines.isEmpty, "new words do not bring it back")
        #expect(live.me.isRunning && live.others.isRunning && rig.recorder.phase == .recording(zoom))
        preview.hideOrShow()
        #expect(Set(preview.shownLines.map(\.segment.text)) == ["before", "meanwhile"] && preview.shownRests.count == 1)
        await rig.stop()
    }

    @Test func theButtonSaysWhatItDoes() async {
        let rig = await running(), preview = rig.recorder.preview
        #expect(preview.hideTitle == "Hide Preview")
        preview.hideOrShow()
        #expect(preview.hideTitle == "Show Preview")
        await rig.stop()
    }

    @Test func theNextRecordingBeginsWithTheWordsInView() async {
        let rig = await running()
        rig.recorder.preview.hideOrShow()
        rig.hear(.me)
        rig.clock += 1
        await rig.stop()
        await rig.record()
        await rig.wait { rig.recorder.preview.isRunning }
        #expect(rig.recorder.isPreviewShown && !rig.recorder.preview.isHidden)
        await rig.stop()
    }

    @Test func theOpenWordsAreApartAndInTheOrderOfTheirBegin() async {
        let rig = await running(), preview = rig.recorder.preview
        rig.clock += 10
        live.others.show(provisional: "first")
        await rig.wait { preview.rests.count == 1 }
        rig.clock += 5
        live.me.show(provisional: "second")
        await rig.wait { preview.rests.count == 2 }
        live.others.show(provisional: "first and more")
        await rig.wait { preview.rests.first?.text == "first and more" }
        #expect(preview.rests.map(\.text) == ["first and more", "second"])
        #expect(preview.rests.map(\.since) == [10, 15])
        #expect(preview.lines.isEmpty)
        live.others.confirm("first and more")
        await rig.wait { preview.rests.count == 1 }
        #expect(preview.rests.map(\.track) == [.me] && preview.lines.count == 1)
        await rig.stop()
    }

    @Test func aMeetingInPersonHasOneTrackAndNoLabel() async {
        let rig = await running(.inPerson)
        #expect(live.loops.count == 1 && !rig.recorder.preview.hasLabels)
        await rig.stop()
    }

    @Test func withoutTheModelThereIsNoPreviewAndNoWord() async {
        live.isHere = false
        let rig = Rig(live: live.engine)
        await rig.recordOne()
        await rig.record()
        await rig.recorder.tick()
        #expect(live.loops.isEmpty && !rig.recorder.isPreviewShown && !rig.recorder.preview.hasStopped)
        await rig.stop()
        #expect(rig.recorder.message == .nothingRecorded(.stopped))
    }

    @Test func oneFailedTrackEndsBothWithOneLineAndKeepsTheWords() async {
        let rig = await running(), preview = rig.recorder.preview
        live.me.confirm("kept")
        await rig.wait { preview.lines.count == 1 }
        live.others.fail(.engine(code: 1))
        await rig.wait { preview.hasStopped }
        #expect(preview.hasStopped && rig.recorder.isPreviewShown && !live.me.isRunning)
        #expect(MeetingPreview.failureLine == "Live text stopped. The recording goes on.")
        #expect(preview.lines.map(\.segment.text) == ["kept"])
        #expect(rig.recorder.phase == .recording(zoom))
        await rig.recorder.tick()
        #expect(live.loops.count == 2, "no new try in this recording")
        await rig.stop()
    }

    /// The words of the old loop are read after the next recording has begun.
    @Test func aLateEventOfAnOldRecordingChangesNothing() async {
        let preview = MeetingPreview(engine: live.engine, now: { 0 }, freeBytes: { 100_000_000_000 })
        _ = preview.begin(start: 0, maximumSeconds: 60, tracks: [.me])
        await waitUntil { live.loops.count == 1 }
        live.loops[0].confirm("old", provisional: "words")
        // Without a break, so that nobody has read them yet.
        preview.forget()
        _ = preview.begin(start: 0, maximumSeconds: 60, tracks: [.me])
        await waitUntil { live.loops.count == 2 }
        live.loops[1].confirm("new")
        await waitUntil { preview.lines.last?.segment.text == "new" }
        #expect(preview.lines.map(\.segment.text) == ["new"])
        #expect(preview.rests.isEmpty && preview.isRunning)
        preview.forget()
    }

    @Test func aModelThatIsFoundAfterStopStartsNoLoop() async {
        let look = SlowLook()
        let rig = Rig(live: PreviewEngine(isHere: { await look.answer() }, makeLoop: live.engine.makeLoop))
        await rig.record()
        await waitUntil { look.isAsked }
        await rig.stop()
        look.isOpen = true
        await waitUntil { look.hasAnswered }
        // The loops would be made right after the answer.
        try? await Task.sleep(for: .milliseconds(100))
        #expect(look.hasAnswered && live.loops.isEmpty && !rig.recorder.preview.isRunning)
    }

    /// 2.6 GB for two tracks: the recording itself needs 1.2 GB.
    @Test(arguments: [(2_600_000_000, true), (2_599_999_999, false), (nil, false)] as [(Int64?, Bool)])
    func theSpaceIsLookedAtBeforeTheStart(space: Int64?, isEnough: Bool) async {
        let rig = Rig(live: live.engine)
        rig.space = space
        await rig.record()
        await rig.wait { rig.recorder.isPreviewShown }
        #expect(rig.recorder.preview.isRunning == isEnough && rig.recorder.preview.hasStopped == !isEnough)
        #expect(live.loops.count == (isEnough ? 2 : 0))
        await rig.stop()
    }

    @Test func theTextFollowsItsEndUntilTheUserScrollsUp() {
        var scroll = PreviewScroll()
        let end = PreviewScroll.Place(offset: 100, height: 200, content: 300)
        let longer = PreviewScroll.Place(offset: 100, height: 200, content: 400)
        scroll.moved(from: end, to: longer)
        #expect(scroll.follows, "new words")
        scroll.moved(from: longer, to: .init(offset: 60, height: 200, content: 400))
        #expect(!scroll.follows, "the user reads further up")
        scroll.moved(from: .init(offset: 60, height: 200, content: 400), to: .init(offset: 60, height: 200, content: 500))
        #expect(!scroll.follows)
        scroll.moved(from: .init(offset: 60, height: 200, content: 500), to: .init(offset: 290, height: 200, content: 500))
        #expect(scroll.follows, "back at the end")
    }
}
