import AVFAudio

/// One tap buffer. Nobody changes it once it is sent.
public struct SoundPiece: @unchecked Sendable {
    public let buffer: AVAudioPCMBuffer

    public init(buffer: AVAudioPCMBuffer) { self.buffer = buffer }
}

/// Why: the picture must never cost the recognition a sample, nor the tap any time.
/// What: copies each tap buffer once and sends the copy two ways. The recognition gets every piece. The picture
/// keeps at most two waiting pieces and drops older ones; it is measured in its own task, outside the tap.
/// Test: `SoundForkTests`
public final class SoundFork: Sendable {
    private let recognition: AsyncStream<SoundPiece>.Continuation
    private let picture: AsyncStream<SoundPiece>.Continuation
    /// Ends after `finish`; for tests.
    let drawing: Task<Void, Never>

    public init(recognition: AsyncStream<SoundPiece>.Continuation,
                picture show: @escaping @Sendable ([SoundFrame]) async -> Void) {
        let (pieces, output) = AsyncStream.makeStream(of: SoundPiece.self, bufferingPolicy: .bufferingNewest(2))
        self.recognition = recognition
        picture = output
        drawing = Task.detached(priority: .utility) {
            let analyzer = SoundAnalyzer()
            for await piece in pieces {
                guard let samples = piece.buffer.floatChannelData?[0] else { continue }
                let all = UnsafeBufferPointer(start: samples, count: Int(piece.buffer.frameLength))
                let frames = analyzer.frames(of: all, rate: piece.buffer.format.sampleRate)
                // The next piece waits until this one is shown, so nothing piles up behind a busy app.
                if !frames.isEmpty { await show(frames) }
            }
        }
    }

    deinit { picture.finish() }

    /// The engine reuses its buffer after the tap returns. NSCopying returns the same class.
    public func send(_ buffer: AVAudioPCMBuffer) {
        let piece = SoundPiece(buffer: buffer.copy() as! AVAudioPCMBuffer)
        recognition.yield(piece)
        picture.yield(piece)
    }

    public func finish() {
        recognition.finish()
        picture.finish()
    }
}
