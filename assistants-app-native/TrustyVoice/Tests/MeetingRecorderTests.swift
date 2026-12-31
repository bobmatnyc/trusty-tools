import AVFAudio
import Foundation
import os
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// Plays the package's capture. `stop` ends the stream as the package does.
final class FakeCapture: CaptureService, @unchecked Sendable {
    let stream = FakeStream<CaptureEvent>()
    private let resumed = OSAllocatedUnfairLock(initialState: 0)
    init() { stream.ended = .stopped(CaptureSummary(chunkCount: 0, frameCount: 0)) }
    var resumes: Int { resumed.withLock { $0 } }
    func start() async throws -> AsyncStream<CaptureEvent> { try stream.start() }
    func resume() async throws { resumed.withLock { $0 += 1 } }
    func stop() async -> CaptureSummary? {
        stream.stop()
        return nil
    }
    func say(_ samples: [Float]) { stream.send(.audio(CaptureChunk(index: 0, startFrame: 0, samples: samples))) }
}

@Suite(.timeLimit(.minutes(1)))
struct MeetingRecorderTests {
    private let capture = FakeCapture()
    private let store = temporaryStore()
    private let sound = [Float](repeating: 0.5, count: 1_600)

    private func makeRecorder(refuses call: RefusingFile.Call? = nil) -> MeetingRecorder {
        MeetingRecorder(capture: capture, makeWriter: { [store] in
            guard let call else { return try MeetingWriter(store: store) }
            return try MeetingWriter(store: store) { try RefusingFile($0, refuses: call, after: 1) }
        })
    }

    /// The outcome, and the names of the events before it.
    private func read(_ events: AsyncStream<MeetingEvent>) async throws -> (names: [String], outcome: MeetingOutcome) {
        var names: [String] = []
        for await event in events {
            switch event {
            case .opened: names.append("opened")
            case .paused: names.append("paused")
            case .resumed: names.append("resumed")
            case .soundSaved: names.append("sound")
            case .interruptionEnded(let shouldResume): names.append("over \(shouldResume)")
            case .deviceLost: names.append("lost")
            case .ended(let outcome): return (names, outcome)
            }
        }
        throw LostRun()
    }

    @Test func theSoundIsInTheFilesWhenTheRecordingEnds() async throws {
        let recorder = makeRecorder()
        let events = try await recorder.start()
        capture.say([Float](repeating: 0, count: 1_600))
        capture.say(sound)
        capture.say(sound)
        await recorder.stop()
        let (names, outcome) = try await read(events)
        #expect(names == ["opened", "sound"], "told once")
        #expect(outcome.error == nil && outcome.releaseError == nil && outcome.isComplete && outcome.hasSound)
        #expect(recorder.progress == MeetingProgress(frames: 4_800, soundParts: 2), "zeros are no sound")
        let recording = try #require(try store.list().first)
        #expect(recording.seconds == 0.3)
        #expect(!recording.isUnfinished)
        #expect(recorder.recordingID == recording.id)
    }

    @Test func interruptionsAndALostDeviceArePassedOnInOrder() async throws {
        let recorder = makeRecorder()
        let events = try await recorder.start()
        capture.say(sound)
        for event in [.interruptionBegan, .interruptionEnded(shouldResume: true), .routeChanged(.newDeviceAvailable),
                      .routeChanged(.oldDeviceUnavailable), .inputRestarted] as [CaptureEvent] { capture.stream.send(event) }
        try await recorder.resume()
        capture.say(sound)
        await recorder.stop()
        let (names, outcome) = try await read(events)
        #expect(names == ["opened", "sound", "paused", "over true", "lost", "resumed", "sound"])
        #expect(outcome.error == nil)
        #expect(capture.resumes == 1)
        #expect(try store.list().first?.seconds == 0.2)
    }

    @Test func aRestartedMicrophoneEndsThePauseBeforeAnySound() async throws {
        let recorder = makeRecorder()
        let events = try await recorder.start()
        for event in [.inputRestarted, .interruptionBegan, .interruptionBegan, .inputRestarted] as [CaptureEvent] {
            capture.stream.send(event)
        }
        await recorder.stop()
        #expect(try await read(events).names == ["opened", "paused", "paused", "resumed"], "only a pause can end")
    }

    @Test func onlyAStopDuringAPauseMissesNothing() async throws {
        for isPaused in [true, false] {
            capture.stream.ended = .stopped(CaptureSummary(chunkCount: 1, frameCount: 1_600, isTailComplete: false))
            let recorder = makeRecorder()
            let events = try await recorder.start()
            capture.say(sound)
            if isPaused { capture.stream.send(.interruptionBegan) }
            await recorder.stop()
            #expect(try await read(events).outcome.isComplete == isPaused)
        }
    }

    /// `finish` comes after the microphone is closed, so only the others must close it.
    @Test(arguments: RefusingFile.Call.allCases)
    func aFileErrorClosesTheMicrophoneAndIsReported(_ call: RefusingFile.Call) async throws {
        let recorder = makeRecorder(refuses: call)
        let events = try await recorder.start()
        for _ in 0..<25 { capture.say(sound) }
        if call == .finish { await recorder.stop() }
        let (_, outcome) = try await read(events)
        #expect(outcome.error?.localizedDescription.contains("Refused") == true)
        #expect(capture.stream.stops == 1)
        #expect(outcome.hasSound == (call != .create))
        #expect(store.recover().error == nil)
        let expected: Double? = switch call {
        case .create: nil
        case .append: 0.1
        case .save: 2
        case .finish: 2.5
        }
        #expect(try store.list().first?.seconds == expected)
    }

    @Test func aStoreThatRefusesTheRecordingClosesTheMicrophone() async throws {
        let recorder = MeetingRecorder(capture: capture, makeWriter: { throw Refusal() })
        let outcome = try await read(try await recorder.start()).outcome
        #expect(outcome.error?.localizedDescription.contains("Refused") == true)
        #expect(!outcome.hasSound)
        #expect(capture.stream.stops == 1)
    }

    @Test func aFailedCaptureKeepsTheSoundAndItsCauses() async throws {
        let recorder = makeRecorder()
        let events = try await recorder.start()
        let cause = CaptureError.Cause(Refusal())
        capture.say(sound)
        capture.stream.send(.sessionReleaseFailed(cause))
        capture.stream.finish(.failed(.restartFailed(cause)))
        let outcome = try await read(events).outcome
        #expect(outcome.error as? CaptureError == .restartFailed(cause))
        #expect(outcome.releaseError as? CaptureError == .sessionReleaseFailed(cause))
        #expect(try store.list().first?.seconds == 0.1)
    }

    @Test func aCaptureThatEndsWithoutAWordIsAnError() async throws {
        let recorder = makeRecorder()
        let events = try await recorder.start()
        capture.say(sound)
        capture.stream.finish(nil)
        #expect(try await read(events).outcome.error is MeetingError)
        #expect(try store.list().count == 1)
    }

    @Test func aDeniedMicrophoneCreatesNoRecording() async throws {
        capture.stream.refusal = CaptureError.microphonePermissionDenied
        let recorder = makeRecorder()
        await #expect(throws: CaptureError.microphonePermissionDenied) { _ = try await recorder.start() }
        #expect(try store.list().isEmpty)
        #expect(Notice(CaptureError.microphonePermissionDenied).needsSettings)
    }
}
