/// Why: the microphone hears the reply. Where the system cannot remove it, the user can still choose how to go on.
/// What: how a conversation avoids hearing itself.
/// Test: `theMicrophoneIsSilentWhileAReplyPlays`; echo itself needs a device.
public enum EchoHandling: Sendable, Equatable {
    /// The system removes the reply from the microphone's sound. Without that the conversation does not start.
    case systemRemoval
    /// Nothing is removed. Only for headphones; the user can interrupt.
    case headphones
    /// Nothing is removed, and the microphone's sound counts as silence while a reply plays. The user cannot
    /// interrupt by voice, only with `stopReply()`.
    case noInterruption
}

/// Why: in `noInterruption` neither the reply nor its last sound in the room may reach the recognition.
/// What: says for each piece of sound whether it counts as silence: while a reply plays, and `room` longer.
/// Test: `theMicrophoneIsSilentWhileAReplyPlays`
struct ReplyMute {
    static let room = Duration.milliseconds(500)
    private var played: Duration?

    mutating func isOn(isPlaying: Bool, at now: Duration) -> Bool {
        if isPlaying { played = now }
        return played.map { now - $0 < Self.room } ?? false
    }
}
