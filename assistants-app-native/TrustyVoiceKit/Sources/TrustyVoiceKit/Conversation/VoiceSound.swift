import Foundation
import os

/// Why: an app shows the wave of whoever speaks, without a microphone or a player of its own.
/// What: a short piece of what is heard now, about 20 ms of the user or 50 ms of the assistant, mono. The user's sound
/// is what is left after the echo removal. Use it to draw only: never keep, log or send it.
/// Test: `VoiceSoundTests`
public struct VoiceSound: Sendable, Equatable {
    public enum Speaker: Sendable, Equatable { case user, assistant }
    public let speaker: Speaker
    public let samples: [Float]
    /// The two speakers have different rates.
    public let sampleRate: Double

    public init(speaker: Speaker, samples: [Float], sampleRate: Double) {
        self.speaker = speaker
        self.samples = samples
        self.sampleRate = sampleRate
    }
}

/// Why: a picture may miss sound, but it may never delay the conversation.
/// What: hands sound to one reader. A slow reader loses the oldest pieces, and without a reader nothing is kept.
/// Test: `aSlowReaderLosesTheOldestSound`, `aSecondReaderReplacesTheFirst`
final class SoundFeed: Sendable {
    static let limit = 8
    private struct Reader: Sendable {
        let id: UUID
        let output: AsyncStream<VoiceSound>.Continuation
    }
    private let reader = OSAllocatedUnfairLock<Reader?>(initialState: nil)

    deinit { reader.withLock { $0 }?.output.finish() }

    func open() -> AsyncStream<VoiceSound> {
        let (stream, output) = AsyncStream.makeStream(of: VoiceSound.self, bufferingPolicy: .bufferingNewest(Self.limit))
        let next = Reader(id: UUID(), output: output)
        let before = reader.withLock { reader in
            defer { reader = next }
            return reader
        }
        before?.output.finish()
        output.onTermination = { [weak self, id = next.id] _ in self?.close(id) }
        return stream
    }

    func show(_ speaker: VoiceSound.Speaker, _ samples: [Float], rate: Double) {
        // Yields outside of the lock: `onTermination` takes it.
        guard !samples.isEmpty, let output = reader.withLock({ $0 })?.output else { return }
        output.yield(VoiceSound(speaker: speaker, samples: samples, sampleRate: rate))
    }

    /// Why: the player says only when a whole piece was heard, and a source can deliver a sentence as one piece.
    /// What: pieces of 50 ms while somebody reads, so that each can be shown when it was heard. Else all in one.
    /// Test: `theAssistantIsShownWhenItIsHeard`, `withoutAReaderThePlayerGetsTheWholePiece`
    func pieces(of samples: [Float], rate: Double) -> [[Float]] {
        let size = Int(rate / 20)
        guard size > 0, samples.count > size, reader.withLock({ $0 != nil }) else { return [samples] }
        return stride(from: 0, to: samples.count, by: size).map { Array(samples[$0..<min($0 + size, samples.count)]) }
    }

    private func close(_ id: UUID) {
        reader.withLock { if $0?.id == id { $0 = nil } }
    }
}

extension ConversationCore {
    /// Whose sound is worth showing now. While a reply plays, the microphone only watches for an interruption.
    var speaker: VoiceSound.Speaker? {
        switch phase {
        case .waiting, .listening, .finishing, .probing: .user
        case .speaking: .assistant
        case .authorizing, .opening, .awaitingAudio, .releasing, .ended: nil
        }
    }
}
