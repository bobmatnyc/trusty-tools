import AVFAudio
import Foundation

/// Why: a caller needs to prove that audio arrives in order and with nothing missing.
/// What: mono Float32 samples at `StreamingCapture.sampleRate`. `index` counts chunks from 0.
/// `startFrame` is the number of frames delivered before this chunk, so time spent
/// interrupted does not advance it.
/// Test: `deliversChunksInOrderFromTheFirstBuffer`
public struct CaptureChunk: Sendable, Equatable {
    public let index: Int
    public let startFrame: Int
    public let samples: [Float]

    public init(index: Int, startFrame: Int, samples: [Float]) {
        self.index = index
        self.startFrame = startFrame
        self.samples = samples
    }
}

/// Why: a caller that stops needs to know whether it holds everything that was said.
/// What: totals for the run. `isTailComplete` is true only when the microphone delivered audio
/// up to the moment of `stop()`. It is false after a late or stopped microphone, a stop while
/// interrupted, and a cancelled reader. `sessionReleaseError` is set when the audio session
/// could not be released; the audio itself is unaffected.
/// Test: `stopDeliversAudioStillBufferedInTheSource`, `stopReportsAnIncompleteTail`,
/// `stopWhileInterruptedReportsAnIncompleteTail`, `inputLostDuringStopReportsAnIncompleteTail`,
/// `stopReportsASessionReleaseFailure`
public struct CaptureSummary: Sendable, Equatable {
    public let chunkCount: Int
    public let frameCount: Int
    public let isTailComplete: Bool
    public let sessionReleaseError: CaptureError?

    public init(chunkCount: Int, frameCount: Int,
                isTailComplete: Bool = true, sessionReleaseError: CaptureError? = nil) {
        self.chunkCount = chunkCount
        self.frameCount = frameCount
        self.isTailComplete = isTailComplete
        self.sessionReleaseError = sessionReleaseError
    }
}

/// Why: audio and everything that disturbs it share one ordered stream, so a caller can place
/// a gap exactly between two chunks.
/// What: `stopped` and `failed` are terminal; the stream finishes after either one.
/// Test: `interruptionPausesUntilResume`, `everyInterruptionIsReported`, `routeChangeIsReportedInOrder`,
/// `configurationChangeRestartsTheInput`
public enum CaptureEvent: Sendable, Equatable {
    case audio(CaptureChunk)
    /// The system took the microphone. Capture is paused until `StreamingCapture.resume()`.
    case interruptionBegan
    /// The interruption is over. Capture stays paused; the caller decides whether to resume.
    case interruptionEnded(shouldResume: Bool)
    /// The audio route changed. Capture continues unless another event says otherwise.
    case routeChanged(AVAudioSession.RouteChangeReason)
    /// Capture restarted on the input: after its hardware was reconfigured, or in `StreamingCapture.resume()`, where
    /// it ends the pause of every `interruptionBegan` before it. Audio may have a gap here.
    case inputRestarted
    /// The audio session could not be released. Sent before `failed`; `stopped` carries it instead.
    case sessionReleaseFailed(CaptureError.Cause)
    case failed(CaptureError)
    case stopped(CaptureSummary)
}

/// Why: an app chooses a message or a retry from the cause, including the OS code.
/// What: every way `StreamingCapture` can refuse or lose a capture.
/// Test: `startFailureThrowsAndAllowsAnotherStart`, `deniedPermissionThrows`,
/// `failedRestartEndsTheStream`, `mediaServicesResetEndsTheStream`
public enum CaptureError: Error, Sendable, Equatable {
    /// The OS error behind a failure.
    public struct Cause: Sendable, Equatable {
        public let domain: String
        public let code: Int
        public let message: String

        public init(_ error: any Error) {
            let error = error as NSError
            (domain, code, message) = (error.domain, error.code, error.localizedDescription)
        }
    }

    case microphonePermissionDenied
    case alreadyRunning
    case notRunning
    /// `stop()` was called while `start()` was still waiting for permission.
    case stoppedBeforeStart
    /// `sessionRelease` is set when the audio session could not be released afterwards either.
    case startFailed(Cause, sessionRelease: Cause? = nil)
    /// `resume()` failed. The capture is still paused; resume again or stop.
    case resumeFailed(Cause)
    /// The input could not restart after a hardware change.
    case restartFailed(Cause)
    case conversionFailed(Cause)
    /// The system audio server restarted. Start a new capture.
    case mediaServicesReset
    case sessionReleaseFailed(Cause)
}

extension CaptureError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .microphonePermissionDenied: "Microphone access is not allowed."
        case .alreadyRunning: "A capture is already running."
        case .notRunning: "No capture is running."
        case .stoppedBeforeStart: "The capture was stopped before it started."
        case .startFailed(let cause, _): "The microphone could not start: \(cause.message)"
        case .resumeFailed(let cause): "The microphone could not resume: \(cause.message)"
        case .restartFailed(let cause): "The microphone could not restart after an audio change: \(cause.message)"
        case .conversionFailed(let cause): "Microphone audio could not be converted: \(cause.message)"
        case .mediaServicesReset: "The system audio service restarted."
        case .sessionReleaseFailed(let cause): "The audio session could not be released: \(cause.message)"
        }
    }
}
