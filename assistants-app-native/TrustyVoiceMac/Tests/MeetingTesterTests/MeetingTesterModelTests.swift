import FileTranscript
import Foundation
import Observation
import Testing
@testable import MeetingTester
@testable import VoiceMacCore

@MainActor struct MeetingTesterModelTests {
    @Test func aNewTesterLeavesTheMicrophoneAlone() async {
        let rig = Rig()
        await rig.recorder.settle()
        rig.recorder.choose()
        await rig.wait { rig.recorder.phase == .choosing([zoom]) }
        rig.recorder.pick(zoom)
        #expect(rig.desk.holder == nil && rig.capture.started.isEmpty)
    }

    @Test func nothingIsRecordedWithoutTheConfirmation() async {
        let rig = Rig()
        await rig.recorder.settle()
        rig.recorder.confirm()
        rig.recorder.choose()
        await rig.wait { rig.recorder.phase == .choosing([zoom]) }
        rig.recorder.confirm()
        rig.recorder.pick(MeetingApp(id: "/other.app", name: "Other", isBrowser: false))
        #expect(rig.recorder.phase == .choosing([zoom]))
        rig.recorder.pick(zoom)
        #expect(rig.recorder.phase == .confirming(zoom))
        rig.recorder.cancel()
        rig.recorder.confirm()
        await rig.recorder.settle()
        #expect(rig.recorder.phase == .idle)
        #expect(rig.capture.started.isEmpty && rig.folders.isEmpty)
        // One confirmation is good for one recording.
        await rig.recordOne()
        rig.recorder.confirm()
        await rig.ask()
        #expect(rig.recorder.phase == .confirming(zoom))
        #expect(rig.capture.started == [zoom])
    }

    /// While `needsRoom` is true the list is away and Full makes room.
    @Test func theMeetingHasItsRoomFromTheChoiceToTheEnd() async {
        let rig = Rig()
        await rig.recorder.settle()
        #expect(!rig.recorder.isBeforeStart && !rig.recorder.needsRoom)
        rig.recorder.choose()
        #expect(rig.recorder.isBeforeStart && rig.recorder.needsRoom, "the choice of the app")
        await rig.wait { rig.recorder.phase == .choosing([zoom]) }
        rig.recorder.pick(zoom)
        #expect(rig.recorder.isBeforeStart && rig.recorder.needsRoom, "the notice")
        rig.recorder.cancel()
        #expect(!rig.recorder.isBeforeStart && !rig.recorder.needsRoom)
        await rig.record()
        #expect(!rig.recorder.isBeforeStart && rig.recorder.needsRoom)
        rig.recorder.stop()
        await rig.recorder.settle()
        #expect(!rig.recorder.needsRoom)
    }

    /// The smallest Full with a kept text. The rows are estimates, on the high side: 16 points for each 72 letters, on a page
    /// 511 points wide.
    @Test(arguments: [[TrackWarning.microphoneSilent, .othersSilent], [.microphoneSilent, .othersQuiet, .othersMissing]])
    func stopIsSeenInTheSmallestWindow(warnings: [TrackWarning]) async {
        let rig = Rig()
        await rig.record()
        let window = FullLayout.windowHeight
        let messages = FullLayout.messagesLimit(window: window, isMeetingFirst: rig.recorder.needsRoom, hasMeetingMessage: false)
        let lines = warnings.reduce(CGFloat(0)) { (sum: CGFloat, warning: TrackWarning) -> CGFloat in
            sum + CGFloat((warning.line.count + 71) / 72) * 16 + 12
        }
        // The edges of the page, the title, the time and Stop.
        let beta: CGFloat = 32, recording: CGFloat = 16 + 12 + 32 + 12 + 28
        #expect(FullLayout.height + messages + 1 + beta + recording + lines <= window)
        await rig.stop()
    }

    @Test func aNewMeetingEndsThePlayingOne() async throws {
        let rig = Rig()
        await rig.recordOne()
        let meeting = try #require(rig.recorder.meetings.first)
        rig.recorder.play(meeting)
        #expect(rig.recorder.playing == meeting.id)
        rig.recorder.choose()
        #expect(rig.recorder.playing == nil && rig.player.files.isEmpty)
        rig.recorder.cancel()
    }

    @Test func aRecordingHasBothTracksAndNothingAfterStop() async throws {
        let rig = Rig()
        await rig.record()
        #expect(rig.recorder.isRunning && rig.desk.holder == .meeting)
        rig.hear(.me, seconds: 2)
        rig.hear(.others, level: 0.25)
        rig.clock += 1
        await rig.stop()
        rig.hear(.me)
        #expect(rig.capture.stops == 1)
        #expect(rig.recorder.message == .saved(.stopped, missing: []))
        let meeting = try #require(rig.recorder.meetings.first)
        #expect(meeting.app == "zoom.us" && meeting.seconds == 1 && meeting.end == .stopped && meeting.missing.isEmpty)
        let sizes = try MeetingTrack.allCases.map { try Data(contentsOf: MeetingStore.file($0, in: meeting.directory)).count }
        #expect(sizes == [32_044, 32_044])
    }

    @Test(arguments: [(.asleep, .asleep), (.fullClosed, .fullClosed)] as [(TesterEnd, MeetingEnd)])
    func theMacAndTheClosedWindowEndARecording(why: TesterEnd, end: MeetingEnd) async {
        let rig = Rig()
        await rig.record()
        rig.hear(.me)
        rig.clock += 1
        rig.desk.askToEnd(why)
        #expect(rig.recorder.phase == .stopping(zoom))
        #expect((try? rig.store.list().first?.end) == end, "closed before the call returns")
        await rig.recorder.settle()
        #expect(rig.recorder.message == .saved(end, missing: [.others]))
        #expect(rig.desk.holder == nil)
    }

    @Test(arguments: [TesterEnd.shortcut, .fullAway]) func aMeetingGoesOn(why: TesterEnd) async {
        let rig = Rig()
        await rig.record()
        rig.desk.askToEnd(why)
        #expect(rig.recorder.phase == .recording(zoom))
        await rig.stop()
    }

    @Test func quitClosesTheFilesAtOnceAndStartsNoText() async throws {
        let rig = Rig()
        await rig.record()
        rig.hear(.me)
        rig.clock += 1
        rig.desk.askToEnd(.quit)
        #expect(try rig.store.list().first?.end == .quit)
        await rig.recorder.settle()
        #expect(rig.texts.isEmpty)
    }

    @Test(arguments: [MeetingEnd.limit, .lowSpace, .appQuit, .microphoneLost, .othersLost])
    func everyLimitEndsARecordingAndSaysSo(end: MeetingEnd) async {
        let rig = Rig(maximumSeconds: 5)
        await rig.record()
        rig.hear(.me)
        rig.hear(.others)
        rig.clock += 1
        await rig.recorder.tick()
        #expect(rig.recorder.phase == .recording(zoom))
        #expect(rig.recorder.seconds == 1)
        switch end {
        case .limit: rig.clock += 4
        case .lowSpace: rig.space = 499_999_999
        case .appQuit: rig.capture.status = CaptureStatus(appRuns: false, appPlays: false, lost: nil)
        case .microphoneLost: rig.capture.status = CaptureStatus(appRuns: true, appPlays: true, lost: .me)
        default: rig.capture.status = CaptureStatus(appRuns: true, appPlays: true, lost: .others)
        }
        await rig.recorder.tick()
        await rig.recorder.settle()
        #expect(rig.recorder.phase == .idle)
        #expect(rig.recorder.message == .saved(end, missing: []))
        #expect(rig.recorder.meetings.first?.end == end)
    }

    @Test func aRefusalRecordsNothingAndSaysWhy() async {
        let rig = Rig()
        await rig.ask()
        let isTaken = rig.desk.take(.conversation) { _ in }
        #expect(isTaken)
        rig.recorder.confirm()
        #expect(rig.recorder.message == .microphoneBusy)
        #expect(rig.recorder.phase == .confirming(zoom))
        rig.desk.giveBack(.conversation)
        rig.isAllowed = false
        rig.recorder.confirm()
        await rig.recorder.settle()
        #expect(rig.recorder.message == .microphoneMissing)
        rig.isAllowed = true
        rig.space = 1_000_000_000
        await rig.ask()
        rig.recorder.confirm()
        await rig.recorder.settle()
        #expect(rig.recorder.message == .notEnoughSpace)
        #expect(rig.capture.started.isEmpty && rig.folders.isEmpty && rig.desk.holder == nil)
        rig.space = nil
        rig.capture.fails = true
        await rig.ask()
        rig.recorder.confirm()
        await rig.wait { rig.recorder.message != nil }
        #expect(rig.recorder.message == .nothingRecorded(.captureFailed))
        await rig.wait { rig.recorder.phase == .idle }
        #expect(rig.folders.isEmpty)
    }

    /// The devices can take seconds to open.
    @Test func anEndDuringTheStartWins() async {
        let rig = Rig()
        rig.capture.hangs = true
        await rig.ask()
        rig.recorder.confirm()
        await rig.wait { rig.capture.isStarting }
        rig.desk.askToEnd(.asleep)
        await rig.recorder.settle()
        // Only now the devices are open.
        rig.capture.release()
        for _ in 0..<50 where rig.recorder.phase == .idle { try? await Task.sleep(for: .milliseconds(1)) }
        #expect(rig.recorder.phase == .idle)
        #expect(rig.capture.stops == 1)
        #expect(rig.recorder.message == .nothingRecorded(.asleep))
        #expect(rig.folders.isEmpty)
    }

    @Test func anEmptyTrackIsNeverSilent() async {
        let rig = Rig()
        await rig.record()
        rig.hear(.me, seconds: 6)
        // What a tap without the permission gives.
        rig.hear(.others, seconds: 6, level: 0)
        rig.clock += 6
        for _ in 0..<1_000 where rig.recorder.warnings != [.othersSilent] {
            await rig.recorder.tick()
            try? await Task.sleep(for: .milliseconds(1))
        }
        #expect(rig.recorder.warnings == [.othersSilent])
        await rig.stop()
        #expect(rig.recorder.message == .saved(.stopped, missing: [.others]))
        #expect(rig.recorder.meetings.first?.missing == [.others], "the list says it too")
        // Two tracks of pure silence stay until the user deletes them.
        await rig.record()
        rig.hear(.me, level: 0)
        rig.clock += 1
        await rig.stop()
        #expect(rig.recorder.message == .onlySilence(.stopped))
        #expect(rig.folders.count == 2)
    }
}

@MainActor struct MeetingTroubleTests {
    /// Zeros can be a quiet meeting; no pieces at all cannot, while the app plays.
    @Test func aTapThatGivesNothingIsOpenedAgainAndThenNamed() async {
        let rig = Rig()
        await rig.record()
        rig.hear(.me, seconds: 30)
        rig.hear(.others)
        rig.capture.status = CaptureStatus(appRuns: true, appPlays: false, lost: nil)
        // Until the writer has both pieces, the lines say that nothing was heard.
        rig.clock += 9
        for _ in 0..<1_000 {
            await rig.recorder.tick()
            if rig.recorder.seconds == 9, rig.recorder.warnings.isEmpty { break }
            try? await Task.sleep(for: .milliseconds(1))
        }
        #expect(rig.capture.reopened == 0, "an app that does not play may give nothing")
        rig.capture.status = CaptureStatus(appRuns: true, appPlays: true, lost: nil)
        rig.clock += 4
        await rig.recorder.tick()
        #expect(rig.capture.reopened == 0)
        rig.clock += 1
        await rig.recorder.tick()
        await rig.recorder.tick()
        #expect(rig.capture.reopened == 1)
        #expect(rig.recorder.warnings.isEmpty)
        rig.clock += 5
        await rig.recorder.tick()
        #expect(rig.capture.reopened == 2)
        #expect(rig.recorder.warnings == [.othersMissing])
        await rig.stop()
    }

    /// The disk stands still, and the sound must not fill the memory instead.
    @Test func aPieceThatDoesNotFitEndsTheRecording() async {
        let rig = Rig(maximumPieces: 1)
        await rig.record()
        let piece = sound(.me, rig.clock, 1)
        for _ in 0..<1_000 { rig.capture.output?(piece) }
        rig.clock += 1
        await rig.wait { rig.recorder.message != nil }
        #expect(rig.recorder.message == .saved(.writeFailed, missing: [.others]))
        await rig.recorder.settle()
        #expect(rig.recorder.phase == .idle)
    }

    @Test func aRecordingThatCouldNotBeClosedSaysSo() async {
        let rig = Rig { _ in
            let file = FakeFile()
            file.refusesFinish = true
            return file
        }
        await rig.record()
        rig.hear(.me)
        rig.clock += 1
        await rig.stop()
        #expect(rig.recorder.message == .notClosed(.stopped))
        #expect(rig.recorder.meetings.count == 1 && rig.recorder.meetings.first?.end == nil, "the next start repairs it")
    }

    @Test func aFailedNoteAboutTheTracksIsWrittenAtTheEnd() async throws {
        let rig = Rig()
        await rig.record()
        let folder = rig.store.root.appending(path: try #require(rig.folders.first)).path(percentEncoded: false)
        rig.clock += 6
        await rig.recorder.tick()
        #expect(rig.recorder.warnings.count == 2)
        // Nothing new can be written into the folder.
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: folder)
        rig.hear(.me)
        rig.hear(.others)
        for _ in 0..<1_000 where !rig.recorder.warnings.isEmpty {
            await rig.recorder.tick()
            try? await Task.sleep(for: .milliseconds(1))
        }
        #expect(rig.recorder.warnings.isEmpty)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: folder)
        rig.clock += 1
        await rig.stop()
        #expect(rig.recorder.meetings.first?.missing == [])
        #expect(rig.recorder.meetings.first?.end == .stopped)
    }

    @Test func theMicrophoneIsGivenBackOnlyWhenTheDevicesAreClosed() async {
        let rig = Rig()
        await rig.record()
        rig.hear(.me)
        rig.clock += 1
        rig.capture.stopHangs = true
        rig.recorder.stop()
        await rig.wait { rig.capture.isStopping }
        #expect(rig.recorder.phase == .stopping(zoom) && rig.desk.holder == .meeting)
        rig.capture.releaseStop()
        await rig.recorder.settle()
        #expect(rig.desk.holder == nil && rig.recorder.meetings.count == 1)
    }

    /// The menu of the robot offers "Stop Meeting" while this is true.
    @Test func aMeetingRunsFromStartUntilItsDevicesAreClosed() async {
        let rig = Rig()
        await rig.ask()
        #expect(!rig.recorder.isRunning, "a question is not a meeting")
        rig.recorder.confirm()
        #expect(rig.recorder.isRunning)
        await rig.wait { rig.recorder.phase == .recording(zoom) }
        #expect(rig.recorder.isRunning)
        await rig.stop()
        #expect(!rig.recorder.isRunning)
    }

    @Test func inPersonRecordsTheMicrophoneOnly() async throws {
        let rig = Rig()
        await rig.ask()
        rig.recorder.cancel()
        rig.recorder.choose()
        await rig.wait { rig.recorder.phase == .choosing([zoom]) }
        rig.recorder.pick(.inPerson)
        rig.recorder.confirm()
        await rig.wait { rig.recorder.phase == .recording(.inPerson) }
        rig.hear(.me, seconds: 6)
        rig.clock += 6
        await rig.recorder.tick()
        #expect(rig.recorder.warnings.isEmpty)
        await rig.stop()
        #expect(rig.recorder.message == .saved(.stopped, missing: []))
        let meeting = try #require(rig.recorder.meetings.first)
        #expect(meeting.inPerson && meeting.tracks == [MeetingStore.file(.me, in: meeting.directory)])
        #expect(rig.texts == [MeetingTracks(you: nil, others: meeting.tracks.first)])
    }
}

@MainActor @Observable final class FakeDictation { var usesApple = true }

@MainActor struct MeetingTextTests {
    @Test func theTextWaitsWhileADictationUsesApplesRecognition() async {
        let rig = Rig(words: [GivenWord(text: "Hello", start: 0, end: 1)]), dictation = FakeDictation()
        rig.recorder.follow { dictation.usesApple }
        rig.recorder.text.openMeeting(MeetingTracks(you: URL(filePath: "/meeting/me.wav"), others: nil))
        await rig.wait { rig.recorder.text.state == .working(.waiting) }
        #expect(rig.recorder.text.state == .working(.waiting))
        dictation.usesApple = false
        await rig.wait { if case .done = rig.recorder.text.state { true } else { false } }
        guard case .done(let transcript) = rig.recorder.text.state else { return #expect(Bool(false), "no text") }
        #expect(transcript.turns.map(\.label) == ["You"])
    }
}

@MainActor struct MeetingListTests {
    @Test func theTextComesByItselfAndLeavesASilentTrackOut() async throws {
        let rig = Rig()
        await rig.recordOne()
        let both = try #require(rig.recorder.meetings.first)
        #expect(rig.texts == [MeetingTracks(you: MeetingStore.file(.me, in: both.directory),
                                            others: MeetingStore.file(.others, in: both.directory))])
        #expect(rig.recorder.textOf == both.id && rig.recorder.isTextShown)
        await rig.record()
        rig.hear(.me)
        rig.clock += 1
        await rig.stop()
        #expect(rig.texts.count == 2 && rig.texts.last?.you != nil && rig.texts.last?.others == nil)
    }

    @Test func deleteRemovesTheSoundAndAllThatWasMadeFromIt() async throws {
        let rig = Rig()
        await rig.recordOne()
        await rig.recordOne()
        #expect(rig.recorder.meetings.count == 2)
        let meeting = try #require(rig.recorder.meetings.first)
        rig.recorder.makeText(meeting)
        rig.recorder.play(meeting)
        #expect(rig.recorder.playing == meeting.id && rig.player.files == meeting.tracks)
        rig.recorder.toDelete = meeting
        #expect(rig.folders.count == 2, "the question deletes nothing")
        await rig.recorder.delete(meeting)
        #expect(rig.recorder.toDelete == nil && rig.recorder.playing == nil && rig.player.files.isEmpty)
        #expect(rig.closed.last == meeting.directory)
        #expect(!rig.folders.contains(meeting.id) && rig.folders.count == 1)
        #expect(rig.recorder.meetings.count == 1)
    }

    @Test func theRunningRecordingIsNotInTheListAndNothingPlays() async throws {
        let rig = Rig()
        await rig.recordOne()
        let meeting = try #require(rig.recorder.meetings.first)
        rig.recorder.play(meeting)
        await rig.record()
        #expect(rig.recorder.playing == nil)
        await rig.recorder.reload()
        #expect(rig.recorder.meetings == [meeting])
        rig.recorder.play(meeting)
        #expect(rig.recorder.playing == nil)
        #expect(rig.folders.count == 2)
        await rig.stop()
    }
}
