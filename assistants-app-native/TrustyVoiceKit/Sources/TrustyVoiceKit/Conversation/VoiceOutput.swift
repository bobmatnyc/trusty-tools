import Foundation

/// Why: a player reports sound as played also on a muted speaker, so only the output itself can tell that nobody heard it.
/// What: the output that the system uses now. Nil means unknown, for example a device without a mute or a volume control;
/// unknown is never a `problem`. The package only reads these values and never changes one. On the iPhone all are unknown:
/// iOS tells an app no mute state.
/// Test: `VoiceOutputTests`
public struct VoiceOutput: Sendable, Equatable {
    public var name: String?
    /// There is an output, and it is alive.
    public var isPresent: Bool?
    public var isMuted: Bool?
    /// From 0 to 1.
    public var volume: Double?

    public init(name: String? = nil, isPresent: Bool? = nil, isMuted: Bool? = nil, volume: Double? = nil) {
        self.name = name
        self.isPresent = isPresent
        self.isMuted = isMuted
        self.volume = volume
    }

    /// Why a reply cannot be heard now. A speaker that is off or turned down at its own knob is not known here.
    public var problem: UnheardReply? {
        if isPresent == false { return .noOutput(name) }
        if isMuted == true { return .muted(name) }
        if let volume, volume <= 0 { return .volumeZero(name) }
        return nil
    }
}

/// Why: a reply that nobody heard must not end as if it was heard.
/// What: the reason, with the name of the output where it is known. `localizedDescription` is one short sentence.
/// Test: `eachReasonNamesTheDevice`
public enum UnheardReply: Error, Sendable, Equatable {
    case muted(String?)
    case volumeZero(String?)
    /// No output at all, or the named one is gone.
    case noOutput(String?)
    /// The reply began on the named output, and the system now uses another one. The named one is unplugged or was changed.
    case outputChanged(String)
    /// The voice delivered nothing, or only silence.
    case noSound(String?)
    /// The reply had text, but no letter and no digit.
    case nothingToSay
    /// The sound went to the player, and no end of it was reported in time.
    case notPlayed(String?)
}

extension UnheardReply: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .muted(let name): "\(name ?? "The sound output") is muted."
        case .volumeZero(let name): "The volume of \(name ?? "the sound output") is zero."
        case .noOutput(let name?): "\(name) is no longer connected."
        case .noOutput(nil): "There is no sound output."
        case .outputChanged(let name): "\(name) is no longer the sound output."
        case .noSound(let name): "The voice made no sound for \(name ?? "the sound output")."
        case .nothingToSay: "There are no words to speak."
        case .notPlayed(let name): "\(name ?? "The sound output") did not confirm that the reply was played."
        }
    }
}
