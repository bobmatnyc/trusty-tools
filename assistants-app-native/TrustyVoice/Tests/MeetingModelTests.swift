import Foundation
import os
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

final class FakeMeeting: MeetingService, @unchecked Sendable {
    let stream = FakeStream<MeetingEvent>()
    private let state = OSAllocatedUnfairLock(initialState: (progress: MeetingProgress(), resumes: 0))
    // Set before use.
    var resumeRefusal: (any Error)?
    /// Runs while the model waits for `resume`.
    var whileResuming: (@MainActor () async -> Void)?
    var recordingID: Recording.ID?
    init() { stream.ended = .ended(MeetingOutcome()) }

    var resumes: Int { state.withLock { $0.resumes } }
    var progress: MeetingProgress { state.withLock { $0.progress } }

    func start() async throws -> AsyncStream<MeetingEvent> { try stream.start() }
    func resume() async throws {
        state.withLock { $0.resumes += 1 }
        await whileResuming?()
        if let resumeRefusal { throw resumeRefusal }
    }
    func stop() async { stream.stop() }
    /// One second reaches the files.
    func write(isSilent: Bool = false) {
        state.withLock {
            $0.progress.frames += WaveFile.sampleRate
            if !isSilent { $0.progress.soundParts += 1 }
        }
    }
}

@MainActor final class FakePlayer: MeetingPlayer {
    private(set) var files: [URL] = []
    private(set) var ended: (@MainActor ((any Error)?) -> Void)?
    var refusal: (any Error)?
    func play(_ files: [URL], ended: @escaping @MainActor ((any Error)?) -> Void) throws {
        if let refusal { throw refusal }
        self.files = files
        self.ended = ended
    }
    func stop() { ended = nil }
}

/// The time between two looks is an hour, so each test calls `look` itself.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct MeetingModelTests {
    private let service = FakeMeeting()
    private let store = temporaryStore()
    private let model: MeetingModel

    init() { model = MeetingModel(service: service, store: store, player: FakePlayer(), second: .seconds(3_600)) }

    private func open() async throws {
        try store.confirmNotice()
        let starts = service.stream.starts
        try await until { !model.isRecovering }
        model.start()
        try await until { service.stream.starts > starts }
        service.stream.send(.opened)
        try await until { model.microphone.state == .open }
    }

    private func record() async throws {
        try await open()
        service.write()
        model.look()
        #expect(model.phase == .recording)
    }

    @Test func nothingRecordsWithoutTheConfirmation() async throws {
        model.start()
        for _ in 0..<20 { await Task.yield() }
        #expect(model.showsNotice)
        #expect(model.phase == .idle)
        #expect(service.stream.starts == 0)
        model.showsNotice = false // Cancel
        model.start()
        #expect(model.showsNotice, "it asks again")
        model.confirmNotice()
        try await until { service.stream.starts == 1 }
        #expect(!model.showsNotice)
        await model.stop()
        try await until { !model.isRecovering }
        model.start()
        #expect(!model.showsNotice, "once is enough")
        try await until { service.stream.starts == 2 }
        await model.stop()
    }

    @Test func aConfirmationThatCannotBeSavedRecordsNothing() async throws {
        try Data().write(to: store.root.deletingLastPathComponent().appending(path: store.root.lastPathComponent))
        model.start()
        model.confirmNotice()
        for _ in 0..<20 { await Task.yield() }
        #expect(service.stream.starts == 0)
        #expect(model.notices.count == 1)
    }

    @Test func recordingShowsOnlyWhileSoundReachesTheFiles() async throws {
        try await open()
        #expect(model.phase == .starting, "the microphone alone is no recording")
        model.look()
        #expect(model.phase == .starting)
        service.write()
        model.look()
        #expect(model.phase == .recording)
        #expect(model.seconds == 1)
        for _ in 0..<MeetingModel.quietLimit {
            service.write(isSilent: true)
            model.look()
        }
        #expect(model.phase == .noSound, "a muted microphone")
        #expect(model.seconds == 4)
        service.write()
        model.look()
        #expect(model.phase == .recording)
        for _ in 0..<MeetingModel.quietLimit { model.look() }
        #expect(model.phase == .noSound, "nothing is written")
        await model.stop()
        #expect(model.phase == .idle)
        #expect(model.notices.isEmpty)
    }

    @Test func noStatusDeniesARecordingThatMayRun() {
        for phase in [MeetingModel.Phase.starting, .recording, .noSound, .stopping] {
            #expect(!phase.title.localizedCaseInsensitiveContains("not recording"), "\(phase)")
        }
        #expect(MeetingModel.Phase.paused.title == "Paused. Not recording.")
    }

    /// Nobody calls `look` here, so only the saved sound itself can change the status.
    @Test func theStatusIsRecordingAsSoonAsSoundIsSaved() async throws {
        let capture = FakeCapture()
        let recorder = MeetingRecorder(capture: capture, makeWriter: { [store] in try MeetingWriter(store: store) })
        let model = MeetingModel(service: recorder, store: store, player: FakePlayer(), second: .seconds(3_600))
        try store.confirmNotice()
        model.start()
        try await until { model.microphone.state == .open }
        try #require(model.phase == .starting, "nothing is known yet")
        capture.say([Float](repeating: 0.5, count: 1_600))
        try await until { model.phase == .recording }
        await model.stop()
    }

    @Test func aMicrophoneThatNeverDeliversSoundIsReported() async throws {
        for isSilent in [true, false] {
            try await open()
            for _ in 0..<MeetingModel.quietLimit {
                #expect(model.phase == .starting)
                if isSilent { service.write(isSilent: true) }
                model.look()
            }
            #expect(model.phase == .noSound)
            await model.stop()
        }
    }

    /// The capture runs again before `resume` returns.
    @Test func thePausedStatusEndsBeforeTheMicrophoneOpensAgain() async throws {
        try await record()
        service.stream.send(.paused)
        try await until { model.phase == .paused }
        let seen = Box<MeetingModel.Phase?>(nil)
        service.whileResuming = { [model] in seen.value = model.phase }
        service.resumeRefusal = Refusal()
        await model.resume()
        #expect(seen.value == .starting)
        #expect(model.phase == .paused, "it did not go on")
        await model.stop()
    }

    @Test func aRecordingThatWritesNothingEndsWithAMessage() async throws {
        try await record()
        for _ in 0..<MeetingModel.stallLimit { model.look() }
        try await until { model.phase == .idle }
        #expect(service.stream.stops == 1)
        #expect(model.notices.count == 1)
    }

    @Test func anInterruptionPausesAndResumes() async throws {
        try await record()
        service.stream.send(.paused)
        try await until { model.phase == .paused }
        for _ in 0..<(MeetingModel.stallLimit + 1) { model.look() }
        #expect(model.phase == .paused, "a long call does not end it")
        service.stream.send(.interruptionEnded(shouldResume: true))
        try await until { model.microphone.state == .open }
        #expect(model.phase == .starting, "no sound yet")
        model.look()
        #expect(model.phase == .starting, "the sound from before the pause does not count")
        service.write()
        model.look()
        #expect(model.phase == .recording)
        #expect(model.notices.isEmpty)
        await model.stop()
    }

    @Test func aRecordingThatDoesNotResumeSaysSoAndCanBeResumed() async throws {
        try await record()
        service.stream.send(.paused)
        service.stream.send(.interruptionEnded(shouldResume: false))
        try await until { model.notices.count == 1 }
        #expect(model.phase == .paused)
        #expect(service.resumes == 0)
        service.resumeRefusal = Refusal()
        await model.resume()
        #expect(model.phase == .paused)
        #expect(model.notices.count == 1, "the newer message replaces the older one")
        #expect(model.notices.first?.text.contains("Refused") == true)
        service.resumeRefusal = nil
        await model.resume()
        #expect(model.microphone.state == .open)
        #expect(model.notices.isEmpty, "it went on after a failed attempt")
        service.stream.send(.paused)
        try await until { model.phase == .paused }
        await model.stop()
        #expect(model.phase == .idle)
    }

    @Test func aResumeByTheUserRemovesTheMessageThatItIsPaused() async throws {
        try await record()
        service.stream.send(.deviceLost)
        service.stream.send(.paused)
        service.stream.send(.interruptionEnded(shouldResume: false))
        try await until { model.notices.count == 2 }
        await model.resume()
        #expect(model.microphone.state == .open)
        #expect(model.notices.count == 1)
        #expect(model.notices.first?.text.contains("disconnected") == true, "other messages stay")
        await model.stop()
    }

    /// The microphone may already run again. The lost device is the last event, so the ones before it were handled.
    @Test func noMessageSaysPausedWhileTheMicrophoneOpensAgain() async throws {
        try await record()
        service.stream.send(.paused)
        service.stream.send(.interruptionEnded(shouldResume: false))
        try await until { model.notices.count == 1 }
        let seen = Box<[String]>([])
        service.whileResuming = { [model, service] in
            seen.value = model.notices.map(\.text)
            await model.becameActive()
            service.stream.send(.interruptionEnded(shouldResume: false))
            service.stream.send(.deviceLost)
            try? await until { model.notices.contains { $0.text.contains("disconnected") } }
            seen.value += model.notices.map(\.text)
        }
        await model.resume()
        #expect(seen.value.count == 1)
        #expect(seen.value.first?.contains("disconnected") == true)
        await model.stop()
    }

    @Test func theMessageThatItIsPausedGoesWithTheRecording() async throws {
        try await record()
        service.stream.send(.paused)
        service.stream.send(.interruptionEnded(shouldResume: false))
        try await until { model.notices.count == 1 }
        await model.stop()
        #expect(model.phase == .idle)
        #expect(model.notices.isEmpty)
    }

    @Test func everyEndThatNobodyAskedForLeavesAMessage() async throws {
        let ends = [(MeetingOutcome(error: Refusal()), 1), (MeetingOutcome(isComplete: false), 1),
                    (MeetingOutcome(hasSound: false), 1), (MeetingOutcome(error: Refusal(), releaseError: Refusal()), 2)]
        for (outcome, messages) in ends {
            try await record()
            service.stream.finish(.ended(outcome))
            try await until { model.phase == .idle }
            #expect(model.notices.count == messages)
            #expect(model.microphone.state == (outcome.releaseError == nil ? .closed : .uncertain))
        }
        service.stream.refusal = CaptureError.microphonePermissionDenied
        try await until { !model.isRecovering }
        model.start()
        try await until { model.phase == .idle }
        #expect(model.notices.map(\.needsSettings) == [true])
    }

    /// The model hears of the second interruption only when the capture already runs again.
    @Test func soundAfterASecondInterruptionEndsThePause() async throws {
        let capture = FakeCapture()
        let recorder = MeetingRecorder(capture: capture, makeWriter: { [store] in try MeetingWriter(store: store) })
        let model = MeetingModel(service: recorder, store: store, player: FakePlayer(), second: .seconds(3_600))
        try store.confirmNotice()
        model.start()
        try await until { model.microphone.state == .open }
        capture.stream.send(.interruptionBegan)
        try await until { model.phase == .paused }
        await model.resume()
        capture.stream.send(.interruptionBegan)
        try await until { model.phase == .paused }
        capture.say([Float](repeating: 0.5, count: 1_600))
        try await until { model.phase == .recording }
        await model.stop()
    }

    /// No sound comes here. The lost device is the last event, so the ones before it were handled.
    @Test func aLateInterruptionDoesNotShowPausedWhileTheMicrophoneRuns() async throws {
        let capture = FakeCapture()
        let recorder = MeetingRecorder(capture: capture, makeWriter: { [store] in try MeetingWriter(store: store) })
        let model = MeetingModel(service: recorder, store: store, player: FakePlayer(), second: .seconds(3_600))
        try store.confirmNotice()
        model.start()
        try await until { model.microphone.state == .open }
        capture.stream.send(.interruptionBegan)
        try await until { model.phase == .paused }
        await model.resume()
        for event in [.interruptionBegan, .inputRestarted, .routeChanged(.oldDeviceUnavailable)] as [CaptureEvent] {
            capture.stream.send(event)
        }
        try await until { !model.notices.isEmpty }
        #expect(model.phase == .starting)
        await model.stop()
    }

    @Test func openingTheAppDuringAPauseTellsHowToGoOn() async throws {
        try await record()
        await model.becameActive()
        #expect(model.notices.isEmpty)
        service.stream.send(.paused)
        try await until { model.phase == .paused }
        await model.becameActive()
        await model.becameActive()
        #expect(model.notices.count == 1, "once, not for each time")
        #expect(model.notices.first?.text.contains("Tap Resume") == true)
        await model.resume()
        #expect(model.notices.isEmpty, "it went on")
        await model.stop()
    }

    @Test func aLostDeviceLeavesAMessage() async throws {
        try await record()
        service.stream.send(.deviceLost)
        try await until { model.notices.count == 1 }
        #expect(model.phase == .recording)
        await model.stop()
    }
}
