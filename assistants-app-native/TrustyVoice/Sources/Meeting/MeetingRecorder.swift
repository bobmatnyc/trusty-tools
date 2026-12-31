import AVFAudio
import Foundation
import os
import TrustyVoiceKit

/// The part of `StreamingCapture` that the recorder uses, so that tests need no microphone.
protocol CaptureService: Sendable {
    func start() async throws -> AsyncStream<CaptureEvent>
    func resume() async throws
    func stop() async -> CaptureSummary?
}

extension StreamingCapture: CaptureService {}

/// What is in the files so far.
struct MeetingProgress: Equatable {
    var frames = 0
    /// Counts parts that held any sound. A muted microphone delivers zeros only.
    var soundParts = 0
}

/// How a recording ended.
struct MeetingOutcome: Sendable {
    /// Why it ended by itself, or why its files could not be closed.
    var error: (any Error)?
    /// The microphone was not released.
    var releaseError: (any Error)?
    var isComplete = true
    var hasSound = true
}

/// Everything but the sound, which goes to the files.
enum MeetingEvent: Sendable {
    case opened
    case paused
    /// The microphone runs again after a pause. Comes before anything more is written.
    case resumed
    /// The first sound since the start or since a pause is in the files. Zeros are no sound.
    case soundSaved
    case interruptionEnded(shouldResume: Bool)
    case deviceLost
    /// Always the last one. The files are closed.
    case ended(MeetingOutcome)
}

/// Records one meeting at a time.
protocol MeetingService: Sendable {
    func start() async throws -> AsyncStream<MeetingEvent>
    func resume() async throws
    func stop() async
    var progress: MeetingProgress { get }
    /// The recording that is being written, or the last one.
    var recordingID: Recording.ID? { get }
}

enum MeetingError: LocalizedError {
    case notSaved(String)
    case captureLost

    var errorDescription: String? {
        switch self {
        case .notSaved(let reason): "The recording ended because it could not be saved: \(reason) What was saved before is kept."
        case .captureLost: "The recording ended unexpectedly. What was saved before is kept."
        }
    }
}

/// Why: the sound must reach the files while the main actor is busy, and must not pile up in memory.
/// What: one task reads the capture and writes each part before it takes the next one. The capture's stream
/// has no limit, so it grows only while a write hangs; `MeetingModel` ends such a recording after 30 s.
/// A write error stops the microphone and is reported at the end.
/// Test: `MeetingRecorderTests`
final class MeetingRecorder: MeetingService {
    private let capture: any CaptureService
    private let makeWriter: @Sendable () throws -> MeetingWriter
    private let written = OSAllocatedUnfairLock(initialState: MeetingProgress())
    private let current = OSAllocatedUnfairLock<Recording.ID?>(initialState: nil)

    init(capture: any CaptureService, makeWriter: @escaping @Sendable () throws -> MeetingWriter) {
        self.capture = capture
        self.makeWriter = makeWriter
    }

    convenience init(store: MeetingStore) {
        self.init(capture: StreamingCapture(), makeWriter: { try MeetingWriter(store: store) })
    }

    var progress: MeetingProgress { written.withLock { $0 } }
    var recordingID: Recording.ID? { current.withLock { $0 } }

    func start() async throws -> AsyncStream<MeetingEvent> {
        current.withLock { $0 = nil }
        let events = try await capture.start()
        written.withLock { $0 = MeetingProgress() }
        let (stream, output) = AsyncStream.makeStream(of: MeetingEvent.self)
        output.yield(.opened)
        Task.detached(priority: .userInitiated) { [self] in
            output.yield(.ended(await record(events, output)))
            output.finish()
        }
        return stream
    }

    func resume() async throws { try await capture.resume() }

    func stop() async { _ = await capture.stop() }

    private func record(_ events: AsyncStream<CaptureEvent>,
                        _ output: AsyncStream<MeetingEvent>.Continuation) async -> MeetingOutcome {
        var outcome = MeetingOutcome()
        var writer: MeetingWriter?
        var isEnded = false, isPaused = false, isSoundReported = false
        func wentOn() {
            if isPaused { output.yield(.resumed) }
            isPaused = false
        }
        /// Keeps the first error and closes the microphone; the stream then ends by itself.
        func failed(_ error: any Error) {
            guard outcome.error == nil else { return }
            outcome.error = MeetingError.notSaved(error.localizedDescription)
            Task { [capture] in _ = await capture.stop() }
        }
        do {
            let new = try makeWriter()
            let id = new.id
            // Before the first sound creates the directory: the list leaves out the recording with this id.
            current.withLock { $0 = id }
            writer = new
        } catch { failed(error) }
        for await event in events {
            switch event {
            case .audio(let chunk):
                // After an error nothing more is written, so that no gap is hidden.
                guard outcome.error == nil, let writer else { continue }
                wentOn()
                do {
                    try writer.append(chunk.samples)
                    let hasSound = chunk.samples.contains { $0 != 0 }, frames = writer.frames
                    written.withLock {
                        $0.frames = frames
                        if hasSound { $0.soundParts += 1 }
                    }
                    if hasSound, !isSoundReported {
                        isSoundReported = true
                        output.yield(.soundSaved)
                    }
                } catch { failed(error) }
            case .interruptionBegan:
                isPaused = true
                isSoundReported = false
                do { try writer?.save() } catch { failed(error) }
                output.yield(.paused)
            case .interruptionEnded(let shouldResume):
                output.yield(.interruptionEnded(shouldResume: shouldResume))
            case .routeChanged(let reason):
                if reason == .oldDeviceUnavailable { output.yield(.deviceLost) }
            case .inputRestarted:
                // The capture may run again before the model has seen every interruption, so its order decides.
                wentOn()
            case .sessionReleaseFailed(let cause):
                outcome.releaseError = CaptureError.sessionReleaseFailed(cause)
            case .failed(let error):
                isEnded = true
                outcome.error = outcome.error ?? error
            case .stopped(let summary):
                isEnded = true
                // A stop during a pause misses nothing: the sound ended with the interruption.
                outcome.isComplete = summary.isTailComplete || isPaused
                outcome.releaseError = summary.sessionReleaseError
            }
        }
        if !isEnded { outcome.error = outcome.error ?? MeetingError.captureLost }
        outcome.hasSound = (writer?.frames ?? 0) > 0
        do { try writer?.finish() } catch {
            outcome.error = outcome.error ?? MeetingError.notSaved(error.localizedDescription)
        }
        return outcome
    }
}
