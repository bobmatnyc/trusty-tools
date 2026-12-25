import AVFAudio
import Foundation

/// The player can no longer play. This ends the reply; a failed sentence does not.
struct PhonePlaybackError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

/// Why: #14217: tests drive `PhoneSpeechOutput` without audio hardware or real waiting.
/// What: plays 16-bit 24 kHz mono PCM in the order given and reports each buffer once it was heard.
/// Test: `PhoneSpeechOutputTests` uses a made-up player.
@MainActor
protocol PhoneSpeechPlayer {
    func schedule(_ data: Data, played: @escaping @MainActor @Sendable (ContinuousClock.Instant) -> Void) throws
    /// Remembers `paused`; `apply` is false while there is nothing to pause or resume.
    func setPaused(_ paused: Bool, apply: Bool)
    func stop()
}

/// Plays through the conversation's echo-cancelled graph, which `PhoneVoice` starts and owns.
@MainActor
final class PhoneEnginePlayer: PhoneSpeechPlayer {
    private let engine: AVAudioEngine
    private let player: AVAudioPlayerNode
    private let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
    private var paused = false

    init(engine: AVAudioEngine, player: AVAudioPlayerNode) {
        self.engine = engine
        self.player = player
    }

    func schedule(_ data: Data, played: @escaping @MainActor @Sendable (ContinuousClock.Instant) -> Void) throws {
        let count = data.count / 2
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count)),
              let target = buffer.floatChannelData?[0] else { throw PhonePlaybackError("Couldn’t prepare voice playback.") }
        buffer.frameLength = AVAudioFrameCount(count)
        data.withUnsafeBytes { bytes in
            for index in 0..<count {
                let sample = bytes.loadUnaligned(fromByteOffset: index * 2, as: Int16.self)
                target[index] = Float(Int16(littleEndian: sample)) / 32768
            }
        }
        guard engine.isRunning else { throw PhonePlaybackError("Voice playback was interrupted.") }
        player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { @Sendable _ in
            let playedAt = ContinuousClock.now
            Task { @MainActor in played(playedAt) }
        }
        if !paused && !player.isPlaying { player.play() }
    }

    func setPaused(_ value: Bool, apply: Bool) {
        paused = value
        guard apply, engine.isRunning else { return }
        if value { player.pause() } else { player.play() }
    }

    func stop() {
        player.stop()
        paused = false
    }
}
