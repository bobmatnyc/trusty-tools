// Derived from Muesli for iOS, https://github.com/Muesli-HQ/muesli-ios
// base 38739a0b0f5b5e5948e3a42165dad27b900fb09a, Muesli/StreamingMeetingRecorder.swift.
// Copyright (c) 2026 Pranav Hari. MIT License; full text in LICENSE-muesli-ios.
// Modifications Copyright (c) 2026 Bob Matsuoka.

import AVFAudio
import Foundation
import os

/// Why: both Trusty voice apps need the same capture, with every word from the first to the last.
/// What: one microphone capture at a time, delivered as an ordered stream of `CaptureEvent`.
/// It holds no speech model and no send policy. All state lives on one serial queue; the
/// microphone's buffers and the system's notifications enter it in arrival order.
/// `AudioSessionPolicy` says who owns the audio session.
/// The app's Info.plist must carry `NSMicrophoneUsageDescription`.
///
///     let capture = StreamingCapture()
///     let events = try await capture.start()
///     for await event in events { ... }   // in one task
///     await capture.stop()                // from another
///
/// Test: `StreamingCaptureTests`
public final class StreamingCapture: @unchecked Sendable {
    /// Samples per second of every `CaptureChunk`.
    public static let sampleRate = SpeechResampler.format.sampleRate

    /// Lets the source's callback name the capture without retaining it. Read only on queue.
    private final class WeakOwner: @unchecked Sendable {
        weak var capture: StreamingCapture?
        init(_ capture: StreamingCapture) { self.capture = capture }
    }

    private struct Run {
        let id: UUID
        let output: AsyncStream<CaptureEvent>.Continuation
        var resampler = SpeechResampler()
        var chunks = 0
        var frames = 0
        var paused = false
        /// Callers waiting in `stop()`. Not empty means that the run is draining.
        var stopping: [CheckedContinuation<CaptureSummary?, Never>] = []
    }

    private let source: any CaptureSource
    private let queue = DispatchQueue(label: "TrustyVoiceKit.capture", qos: .userInitiated)
    private let log = Logger(subsystem: "TrustyVoiceKit", category: "capture")
    // All are accessed only on queue.
    private var run: Run?
    private var pendingStart: UUID?
    /// Result of a run whose reader was cancelled, kept for the next `stop()`.
    private var unclaimed: CaptureSummary?

    /// Captures from the device's microphone. Nothing is opened until `start()`.
    public convenience init(session: AudioSessionPolicy = .managed(.recording)) {
        self.init(source: MicrophoneSource(policy: session))
    }

    init(source: any CaptureSource) { self.source = source }

    deinit {
        guard let run else { return }
        // Nobody holds the capture any more, so a release error can only be logged.
        release()
        run.output.finish()
    }

    /// Why: the caller must hold the stream before the first sample exists.
    /// What: asks for microphone permission if needed, opens the microphone and returns the
    /// stream. The stream buffers without limit, so audio that arrives before the caller reads
    /// is kept. Cancelling the task that reads the stream closes the microphone and discards the
    /// tail; call `stop()` to keep it. After such a cancel, call `stop()` before the next `start()`
    /// to receive an error from releasing the audio session; a new start discards it.
    /// Throws `CaptureError`. When the calling task is cancelled
    /// during the permission prompt, throws `CancellationError` once the prompt is answered.
    /// Test: `deliversChunksInOrderFromTheFirstBuffer`, `startFailureThrowsAndAllowsAnotherStart`,
    /// `cancelDuringThePermissionPromptPreventsCapture`, `releaseFailureReachesAFailedStart`,
    /// `stopDuringThePermissionPromptPreventsCapture`, `secondStartIsRefused`,
    /// `cancelledReaderReleasesTheMicrophone`
    public func start() async throws -> AsyncStream<CaptureEvent> {
        let id = UUID()
        try await onQueue { [self] in
            guard run == nil, pendingStart == nil else { throw CaptureError.alreadyRunning }
            pendingStart = id
            unclaimed = nil
        }
        let allowed = await source.requestAccess()
        let cancelled = Task.isCancelled
        return try await onQueue { [self] in
            guard pendingStart == id else { throw CaptureError.stoppedBeforeStart }
            pendingStart = nil
            if cancelled { throw CancellationError() }
            guard allowed else { throw CaptureError.microphonePermissionDenied }
            return try open(id)
        }
    }

    /// Why: only the app knows whether an interrupted recording should go on.
    /// What: restarts the microphone after an interruption, in the same stream, and sends `.inputRestarted`
    /// before any new audio. Does nothing when capture is not paused. Throws `CaptureError.notRunning` or `.resumeFailed`; after
    /// `.resumeFailed` the capture is still paused.
    /// Test: `interruptionPausesUntilResume`, `failedResumeStaysPaused`
    public func resume() async throws {
        try await onQueue { [self] in
            guard let run, run.stopping.isEmpty else { throw CaptureError.notRunning }
            guard run.paused else { return }
            do { try source.restart() } catch { throw CaptureError.resumeFailed(.init(error)) }
            self.run?.paused = false
            // Only this queue knows whether an interruption came before the restart or after it.
            run.output.yield(.inputRestarted)
        }
    }

    /// Why: the end of the last word is still in the microphone's buffer when the user taps stop.
    /// What: waits for audio up to this moment, at most one second, sends it, sends `.stopped`,
    /// and finishes the stream. Returns the same summary, or nil when nothing was running or the
    /// capture failed first. Concurrent calls return the same result. After the reader was
    /// cancelled, the first call returns that run's summary.
    /// Test: `stopDeliversAudioStillBufferedInTheSource`, `stopFlushesTheConverter`,
    /// `stopWithoutStartReturnsNil`, `concurrentStopsShareOneResult`, `restartAfterStop`,
    /// `releaseFailureReachesStopAfterACancelledReader`
    @discardableResult
    public func stop() async -> CaptureSummary? {
        await withCheckedContinuation { continuation in
            queue.async { [self] in
                pendingStart = nil
                guard let current = run else {
                    continuation.resume(returning: unclaimed)
                    unclaimed = nil
                    return
                }
                run?.stopping.append(continuation)
                guard current.stopping.isEmpty else { return }
                // An interrupted microphone has no audio up to this moment.
                guard !current.paused else { finish(current.id, tailComplete: false); return }
                source.drain { [self] complete in
                    queue.async { [self] in finish(current.id, tailComplete: complete) }
                }
            }
        }
    }

    private func onQueue<T: Sendable>(_ work: @escaping @Sendable () throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { continuation.resume(with: Result(catching: work)) }
        }
    }

    // MARK: On queue

    private func open(_ id: UUID) throws -> AsyncStream<CaptureEvent> {
        let (stream, output) = AsyncStream.makeStream(of: CaptureEvent.self, bufferingPolicy: .unbounded)
        run = Run(id: id, output: output)
        // The callback thread must never hold a strong reference to the capture, not even briefly:
        // if the app let go at that moment, deinit would tear the engine down on its own thread.
        let owner = WeakOwner(self)
        do {
            try source.start { [queue] event in
                queue.async { owner.capture?.handle(event, for: id) }
            }
        } catch {
            run = nil
            let releaseFailure = release()
            output.finish()
            throw CaptureError.startFailed(.init(error), sessionRelease: releaseFailure)
        }
        output.onTermination = { [weak self] reason in
            guard case .cancelled = reason else { return }
            self?.queue.async { [weak self] in
                self?.abandon(id)
            }
        }
        return stream
    }

    private func handle(_ event: SourceEvent, for id: UUID) {
        guard let run, run.id == id else { return }
        switch event {
        case .buffer(let buffer):
            // A part that was under way when the interruption began. resume() ends the pause before new sound.
            guard !run.paused else { return }
            deliver { try $0.convert(buffer) }
        case .interruptionBegan:
            self.run?.paused = true
            // The input ends here, so the converter's tail belongs before the event.
            guard deliver({ try $0.flush() }) else { return }
            run.output.yield(.interruptionBegan)
            if !run.stopping.isEmpty { finish(id, tailComplete: false) }
        case .interruptionEnded(let shouldResume):
            run.output.yield(.interruptionEnded(shouldResume: shouldResume))
        case .routeChanged(let reason):
            run.output.yield(.routeChanged(reason))
        case .configurationChanged:
            // The input died before the audio that stop() waits for arrived.
            guard run.stopping.isEmpty else { finish(id, tailComplete: false); return }
            // A paused capture restarts in resume().
            guard !run.paused, deliver({ try $0.flush() }) else { return }
            do {
                try source.restart()
                run.output.yield(.inputRestarted)
            } catch { fail(.restartFailed(.init(error))) }
        case .mediaServicesReset:
            if deliver({ try $0.flush() }) { fail(.mediaServicesReset) }
        }
    }

    /// Sends what `convert` returns. Returns false when it failed and ended the run.
    @discardableResult
    private func deliver(_ convert: (inout SpeechResampler) throws -> [Float]) -> Bool {
        guard var current = run else { return false }
        do {
            let samples = try convert(&current.resampler)
            if !samples.isEmpty {
                current.output.yield(.audio(.init(index: current.chunks, startFrame: current.frames, samples: samples)))
                current.chunks += 1
                current.frames += samples.count
            }
            run = current
            return true
        } catch {
            fail(.conversionFailed(.init(error)))
            return false
        }
    }

    private func finish(_ id: UUID, tailComplete: Bool) {
        guard run?.id == id, deliver({ try $0.flush() }), let run else { return }
        let summary = close(run, tailComplete: tailComplete)
        end(with: .stopped(summary), summary: summary)
    }

    /// The reader is gone, so `stop()` is the only way left to tell the caller how the run ended.
    private func abandon(_ id: UUID) {
        guard let run, run.id == id else { return }
        let summary = close(run, tailComplete: false)
        if run.stopping.isEmpty { unclaimed = summary }
        end(with: nil, summary: summary)
    }

    private func close(_ run: Run, tailComplete: Bool) -> CaptureSummary {
        CaptureSummary(chunkCount: run.chunks, frameCount: run.frames, isTailComplete: tailComplete,
                       sessionReleaseError: release().map { .sessionReleaseFailed($0) })
    }

    private func fail(_ error: CaptureError) {
        if let cause = release() { run?.output.yield(.sessionReleaseFailed(cause)) }
        end(with: .failed(error), summary: nil)
    }

    private func end(with event: CaptureEvent?, summary: CaptureSummary?) {
        guard let ended = run else { return }
        run = nil
        if let event { ended.output.yield(event) }
        ended.output.finish()
        ended.stopping.forEach { $0.resume(returning: summary) }
    }

    /// Closes the source and returns why the audio session could not be released, if so.
    @discardableResult
    private func release() -> CaptureError.Cause? {
        do {
            try source.stop()
            return nil
        } catch {
            log.error("Audio session release failed: \(error.localizedDescription, privacy: .public)")
            return .init(error)
        }
    }
}
