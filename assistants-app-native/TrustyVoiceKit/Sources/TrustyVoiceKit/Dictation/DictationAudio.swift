import AVFAudio

/// Why: an app that runs its own audio engine, such as one that also speaks, feeds dictation itself.
/// What: a source of microphone audio. `start` runs only after `requestAccess` returned true. Its
/// stream must keep audio until it is read and must finish when the reading task is cancelled.
/// `stop` sends the audio up to this moment, then `ended`, and closes the microphone. It returns why
/// the audio session could not be released, also when the reader was cancelled first. It is safe to
/// call when not started.
/// Creating a source must not activate audio or ask for permission.
/// Test: `FakeAudio` stands in for it in `DictationTests`.
public protocol DictationAudio: Sendable {
    func requestAccess() async -> Bool
    func start() async throws -> AsyncStream<DictationAudioEvent>
    func stop() async -> (any Error)?
}

/// Why: audio and its end share one ordered stream, so no sound is dropped at the stop.
/// What: samples are mono Float32 at `StreamingCapture.sampleRate`. `ended` and `failed` are terminal.
/// `isComplete` is false when the end of the audio is missing.
/// Test: `soundStillOnItsWayAtTheStopIsHeard`, `captureEventsThatEndADictation`
public enum DictationAudioEvent: Sendable {
    case samples([Float])
    /// The audio session could not be released. Send it before `ended` or `failed`.
    case releaseFailed(any Error)
    case ended(isComplete: Bool)
    case failed(any Error)
}

/// Why: the only place where dictation depends on `StreamingCapture`.
/// What: an interruption or a disconnected device ends the dictation; other route changes do not.
/// Test: `DictationCaptureTests`, `captureEventsThatEndADictation`; permission and the microphone
/// need a device.
struct CaptureAudio: DictationAudio {
    let capture: StreamingCapture

    /// Asked apart from `start`, so the permission question does not use up the time to open the microphone.
    func requestAccess() async -> Bool {
        if AVAudioApplication.shared.recordPermission == .granted { return true }
        return await AVAudioApplication.requestRecordPermission()
    }

    func start() async throws -> AsyncStream<DictationAudioEvent> {
        let events: AsyncStream<CaptureEvent>
        do {
            events = try await capture.start()
        } catch let error as CaptureError {
            throw Self.error(error)
        }
        let (stream, output) = AsyncStream.makeStream(of: DictationAudioEvent.self)
        let pump = Task {
            for await event in events {
                for event in Self.events(from: event) { output.yield(event) }
            }
            output.finish()
        }
        // Cancelling the capture's reader closes the microphone.
        output.onTermination = { _ in pump.cancel() }
        return stream
    }

    func stop() async -> (any Error)? {
        await capture.stop()?.sessionReleaseError.map { Self.error($0) }
    }

    static func events(from event: CaptureEvent) -> [DictationAudioEvent] {
        switch event {
        case .audio(let chunk): return [.samples(chunk.samples)]
        case .interruptionBegan: return [.failed(DictationError.interrupted)]
        case .routeChanged(.oldDeviceUnavailable): return [.failed(DictationError.audioDeviceDisconnected)]
        case .sessionReleaseFailed(let cause): return [.releaseFailed(Self.error(.sessionReleaseFailed(cause)))]
        case .failed(let error): return [.failed(Self.error(error))]
        case .stopped(let summary):
            let release = summary.sessionReleaseError.map { DictationAudioEvent.releaseFailed(Self.error($0)) }
            return (release.map { [$0] } ?? []) + [.ended(isComplete: summary.isTailComplete)]
        case .routeChanged, .interruptionEnded, .inputRestarted: return []
        }
    }

    private static func error(_ error: CaptureError) -> DictationError {
        error == .microphonePermissionDenied ? .microphonePermissionDenied : .capture(error)
    }
}
