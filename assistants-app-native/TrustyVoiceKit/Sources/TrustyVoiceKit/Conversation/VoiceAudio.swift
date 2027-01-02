import Foundation

/// The delays of the current audio route.
struct VoiceLatency: Sendable, Equatable {
    /// From the air to the app, and from the app to the air.
    var input = Duration.zero
    var output = Duration.zero
    /// One hardware buffer.
    var buffer = Duration.zero
}

enum PlaybackError: LocalizedError, Equatable {
    case notRunning, audioLost, badFormat
    var errorDescription: String? {
        switch self {
        case .notRunning: "The audio engine is not running."
        case .audioLost: "An audio change cut the reply off."
        case .badFormat: "The reply's audio has an unusable format."
        }
    }
}

/// Why: echo cancellation needs the microphone and the player in one engine, and tests need neither.
/// What: the microphone of `DictationAudio` with a player for mono samples at the speech source's rate.
/// Every player call is safe in any state and may come while the microphone starts or stops.
/// `stop` also silences the player.
/// Test: `FakeVoiceAudio` stands in for it in `VoiceConversationTests`.
protocol VoiceAudio: DictationAudio {
    var latency: VoiceLatency { get }
    /// The last reading of the output. It returns at once and orders a new one.
    var output: VoiceOutput { get }
    /// Queues audio. `done` runs once, on any thread: with true after it was heard, with false when an
    /// audio change discarded it. It does not run after `stopPlayback`.
    func play(_ samples: [Float], done: @escaping @Sendable (Bool) -> Void) throws
    /// Audio queued while paused waits for `resumePlayback`.
    func pausePlayback()
    func resumePlayback()
    /// Discards what is queued and forgets a pause.
    func stopPlayback()
}
