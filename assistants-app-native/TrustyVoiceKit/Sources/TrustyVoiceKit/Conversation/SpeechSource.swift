/// Why: each app has its own voice, such as a server's or the system's.
/// What: turns one part of a reply into mono Float32 audio at `sampleRate`, which never changes. The
/// stream delivers audio in order and finishes, or throws. Throw `SpeechSourceError.timedOut` for a
/// time-out; any other error is an ordinary failure. A source that wants a second try makes it itself.
/// It must stop its work when the reading task is cancelled. One part is requested at a time.
/// Creating a source must not activate audio.
/// Test: `FakeSpeech` stands in for it in `VoiceConversationTests`.
public protocol SpeechSource: Sendable {
    var sampleRate: Double { get }
    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error>
}

/// Why: two time-outs end a reply, but it takes three other failures.
/// What: the errors with a meaning of their own for the package.
/// Test: `twoTimeoutsEndTheReply`
public enum SpeechSourceError: Error, Sendable, Equatable {
    case timedOut
    /// The system has no voice for the locale.
    case noVoice
}
