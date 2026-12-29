import Foundation
import os
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

@MainActor @Suite(.timeLimit(.minutes(1)))
struct MeetingListTests {
    private let store = temporaryStore()
    private let player = FakePlayer()

    private func makeModel(_ store: MeetingStore) -> MeetingModel {
        MeetingModel(service: FakeMeeting(), store: store, player: player)
    }

    private func save() throws {
        let writer = try MeetingWriter(store: store)
        try writer.append([Float](repeating: 0.5, count: 1_600))
        try writer.finish()
    }

    @Test func anUnfinishedRecordingIsFoundAfterARestart() async throws {
        let writer = try MeetingWriter(store: store)
        try writer.append([Float](repeating: 0.5, count: 1_600))
        let model = makeModel(store)
        await model.reload()
        #expect(model.recordings.map(\.isUnfinished) == [false])
        #expect(model.recordings.first?.seconds == 0.1)
        #expect(model.notices.count == 1)
        await model.reload()
        #expect(model.notices.count == 1, "it is told once")
    }

    @Test func theRunningRecordingIsNotTouched() async throws {
        let service = FakeMeeting()
        let model = MeetingModel(service: service, store: store, player: player)
        try store.confirmNotice()
        model.start()
        try await until { service.stream.starts == 1 }
        let other = try store.begin(at: Date(timeIntervalSince1970: 1))
        service.recordingID = try store.begin(at: Date(timeIntervalSince1970: 2)).lastPathComponent
        await model.reload()
        #expect(model.recordings.map(\.id) == [other.lastPathComponent], "only the running one is left out")
        #expect(try store.list().map(\.isUnfinished) == [true, true])
        await model.stop()
    }

    /// The service still names the recording before, which could not be closed.
    @Test func anUnfinishedRecordingIsListedWhileTheNextOneStarts() async throws {
        let service = FakeMeeting()
        let model = MeetingModel(service: service, store: store, player: player)
        try store.confirmNotice()
        let unfinished = try store.begin().lastPathComponent
        service.recordingID = unfinished
        model.start()
        await model.reload()
        #expect(model.recordings.map(\.id) == [unfinished])
        await model.stop()
    }

    /// The hook holds the start where the writer exists, but its id is not known yet.
    @Test func aStartingRecordingIsNeverListed() async throws {
        try save()
        try store.confirmNotice()
        let saved = try store.list().map(\.id)
        let isHeld = OSAllocatedUnfairLock(initialState: false)
        let goOn = DispatchSemaphore(value: 0)
        let capture = FakeCapture()
        let recorder = MeetingRecorder(capture: capture, makeWriter: { [store] in
            let writer = try MeetingWriter(store: store)
            isHeld.withLock { $0 = true }
            goOn.wait()
            return writer
        })
        let model = MeetingModel(service: recorder, store: store, player: player, second: .seconds(3_600))
        model.start()
        try await until { isHeld.withLock { $0 } }
        #expect(recorder.recordingID == nil)
        await model.reload()
        #expect(model.recordings.map(\.id) == saved, "while it starts")
        goOn.signal()
        capture.say([Float](repeating: 0.5, count: 1_600))
        try await until { recorder.progress.frames > 0 }
        await model.reload()
        #expect(try store.list().count == 2)
        #expect(model.recordings.map(\.id) == saved, "while it runs")
        await model.stop()
        try await until { model.recordings.count == 2 }
        #expect(model.recordings.allSatisfy { !$0.isUnfinished })
    }

    /// The store refuses the directory of the new recording, and later takes one.
    @Test func afterAFailedStartTheNextOneRecords() async throws {
        try save()
        try store.confirmNotice()
        func allow(_ permissions: Int) throws {
            try FileManager.default.setAttributes([.posixPermissions: permissions],
                                                  ofItemAtPath: store.root.path(percentEncoded: false))
        }
        let capture = FakeCapture()
        let recorder = MeetingRecorder(capture: capture, makeWriter: { [store] in try MeetingWriter(store: store) })
        let model = MeetingModel(service: recorder, store: store, player: player, second: .seconds(3_600))
        try allow(0o500)
        model.start()
        try await until { capture.stream.starts == 1 }
        capture.say([Float](repeating: 0.5, count: 1_600))
        try await until { model.microphone.state == .closed }
        try allow(0o700)
        #expect(model.notices.count == 1)
        // The end reads the list again.
        try await until { model.recordings.count == 1 }
        model.start()
        try await until { capture.stream.starts == 2 }
        capture.say([Float](repeating: 0.5, count: 1_600))
        try await until { recorder.progress.frames > 0 }
        await model.stop()
        try await until { model.recordings.count == 2 }
    }

    /// The hook holds the recovery where it closes the recording.
    @Test func recoveryRunsOffTheMainActorAndNothingRecordsBeforeItsEnd() async throws {
        let writer = try MeetingWriter(store: store)
        try writer.append([Float](repeating: 0.5, count: 1_600))
        try store.confirmNotice()
        let wasOnMain = OSAllocatedUnfairLock<Bool?>(initialState: nil)
        let goOn = DispatchSemaphore(value: 0)
        var slow = store
        slow.remove = { url in
            wasOnMain.withLock { $0 = Thread.isMainThread }
            // On the main thread nobody could signal.
            if !Thread.isMainThread { goOn.wait() }
            try FileManager.default.removeItem(at: url)
        }
        let service = FakeMeeting()
        let model = MeetingModel(service: service, store: slow, player: player)
        let reading = Task { await model.reload() }
        try await until { wasOnMain.withLock { $0 } != nil }
        #expect(wasOnMain.withLock { $0 } == false)
        #expect(model.isRecovering)
        model.start()
        #expect(!model.microphone.state.isRunning)
        #expect(model.notices.count == 1, "it says why")
        goOn.signal()
        await reading.value
        model.start()
        try await until { service.stream.starts == 1 }
        await model.stop()
    }

    @Test func playingEndsWithoutOrWithAnError() async throws {
        try save()
        let model = makeModel(store)
        await model.reload()
        let recording = try #require(model.recordings.first)
        model.play(recording)
        #expect(model.playing == recording.id)
        #expect(player.files == recording.chunks)
        player.ended?(nil)
        #expect(model.playing == nil)
        #expect(model.notices.isEmpty)
        model.play(recording)
        player.ended?(Refusal())
        #expect(model.playing == nil)
        #expect(model.notices.count == 1)
        player.refusal = Refusal()
        model.play(recording)
        #expect(model.playing == nil)
        #expect(model.notices.count == 2)
        player.refusal = nil
        model.mayPlay = { false }
        model.play(recording)
        #expect(model.playing == nil)
        #expect(model.notices.count == 3)
    }

    @Test func deleteStopsThePlayerAndRemovesTheRecording() async throws {
        try save()
        let model = makeModel(store)
        await model.reload()
        let recording = try #require(model.recordings.first)
        model.play(recording)
        model.toDelete = recording
        #expect(model.recordings.count == 1, "the question alone deletes nothing")
        await model.delete(recording)
        #expect(model.playing == nil)
        #expect(model.toDelete == nil)
        #expect(model.recordings.isEmpty)
        #expect(model.notices.isEmpty)
    }

    @Test func aFailedDeleteSaysSoAndKeepsTheRecordingInTheList() async throws {
        try save()
        var refusing = store
        refusing.remove = { _ in throw Refusal() }
        let model = makeModel(refusing)
        await model.reload()
        await model.delete(try #require(model.recordings.first))
        #expect(model.recordings.count == 1)
        #expect(model.notices.first?.text.contains("not deleted") == true)
    }

    @Test func aListThatCannotBeReadSaysSo() async throws {
        try Data().write(to: store.root.deletingLastPathComponent().appending(path: store.root.lastPathComponent))
        let model = makeModel(store)
        await model.reload()
        #expect(model.notices.count == 2)
    }
}

/// Dictation, conversation and a meeting never hold the microphone together.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct MeetingExclusionTests {
    private let dictation = FakeDictation()
    private let conversation = FakeConversation()
    private let service = FakeMeeting()
    private let player = FakePlayer()
    private let model: AppModel

    init() throws {
        let store = temporaryStore()
        try store.confirmNotice()
        model = AppModel(dictation: dictation, conversation: conversation, replies: FakeReplies(),
                         meeting: MeetingModel(service: service, store: store, player: player),
                         route: AudioRoute(center: NotificationCenter(), read: { "Input: A. Output: B." }), language: "German")
    }

    private func record() async throws {
        model.meeting.start()
        try await until { service.stream.starts == 1 }
        service.stream.send(.opened)
        try await until { model.meeting.microphone.state == .open }
    }

    @Test func aMeetingStopsTheOtherModesFirst() async throws {
        model.dictation.start()
        try await until { dictation.stream.starts == 1 }
        dictation.stream.send(.microphone(isOpen: true))
        try await until { model.microphone == .open }
        try await record()
        #expect(dictation.stream.stops == 1)
        #expect(model.dictation.microphone.state == .closed)
        await model.meeting.stop()
    }

    @Test func aMeetingIsNotEndedByAnotherModeATabOrTheBackground() async throws {
        try await record()
        model.dictation.start()
        model.conversation.start()
        model.mode = .meetings
        model.mode = .dictation
        await model.leaveScreen()
        for _ in 0..<20 { await Task.yield() }
        #expect(dictation.stream.starts == 0)
        #expect(conversation.stream.starts == 0)
        #expect(model.notices.count == 2, "both starts are refused with a message")
        #expect(service.stream.stops == 0)
        #expect(model.microphone == .open)
        service.stream.send(.paused)
        try await until { model.microphone == .paused }
        model.dictation.start()
        #expect(!model.dictation.microphone.state.isRunning, "a paused meeting needs the microphone back")
        await model.meeting.stop()
        #expect(model.microphone == .closed)
    }

    @Test func nothingPlaysWhileAMicrophoneIsOpen() async throws {
        #expect(model.meeting.mayPlay())
        model.dictation.start()
        #expect(!model.meeting.mayPlay())
        await model.dictation.stop()
        #expect(model.meeting.mayPlay())
    }
}
