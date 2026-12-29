import AVFAudio
import os

/// Why: an app without a voice of its own can speak with the system's, on the device and offline.
/// What: `AVSpeechSynthesizer` audio for `locale`, as samples; it never plays anything itself. A locale
/// without a voice throws `SpeechSourceError.noVoice`, and 10 s without a buffer throw `.timedOut`.
/// Creating it does nothing.
/// Test: `synthesizerBuffersBecomeOneStream`, `aSilentSynthesizerTimesOut`; the voices themselves need a device.
public final class AppleSpeechSource: SpeechSource {
    public let sampleRate = 24_000.0
    private let language: String

    public init(locale: Locale) { language = locale.identifier(.bcp47) }

    public func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        guard let voice = AVSpeechSynthesisVoice(language: language) else {
            return AsyncThrowingStream { $0.finish(throwing: SpeechSourceError.noVoice) }
        }
        let utterance = AVSpeechUtterance(string: text)
        utterance.voice = voice
        let job = SynthesisJob()
        return SynthesisWriter.stream(sampleRate: sampleRate, clock: SystemDictationClock(), onEnd: { job.end() }) {
            job.start(utterance, $0)
        }
    }
}

/// Keeps the synthesizer alive until its stream has ended.
private final class SynthesisJob: @unchecked Sendable {
    private let synthesizer = OSAllocatedUnfairLock<AVSpeechSynthesizer?>(uncheckedState: AVSpeechSynthesizer())

    func start(_ utterance: AVSpeechUtterance, _ receive: @escaping @Sendable (AVAudioBuffer) -> Void) {
        synthesizer.withLockUnchecked { $0 }?.write(utterance, toBufferCallback: receive)
    }

    func end() {
        let ended = synthesizer.withLockUnchecked { state in
            defer { state = nil }
            return state
        }
        ended?.stopSpeaking(at: .immediate)
    }
}

/// Why: the synthesizer chooses its own format and marks the end with an empty buffer.
/// What: converts its buffers to one format and finishes the stream at the first empty one. The
/// system can also fail without a word; then `patience` without a buffer ends the stream.
/// Test: `synthesizerBuffersBecomeOneStream`, `aSilentSynthesizerTimesOut`
final class SynthesisWriter: @unchecked Sendable {
    private let output: AsyncThrowingStream<[Float], any Error>.Continuation
    private let resampler: OSAllocatedUnfairLock<SpeechResampler>
    private let progress = OSAllocatedUnfairLock(initialState: Duration.zero)
    private let clock: any DictationClock
    static let patience = Duration.seconds(10)

    /// `start` gets the receiver of the synthesizer's buffers. `onEnd` runs once, also after a cancel.
    static func stream(sampleRate: Double, clock: any DictationClock, onEnd: @escaping @Sendable () -> Void,
                       start: (@escaping @Sendable (AVAudioBuffer) -> Void) -> Void)
        -> AsyncThrowingStream<[Float], any Error> {
        let (stream, output) = AsyncThrowingStream.makeStream(of: [Float].self, throwing: (any Error).self)
        let writer = SynthesisWriter(output, sampleRate: sampleRate, clock: clock)
        let watch = Task { await writer.watch() }
        output.onTermination = { _ in
            watch.cancel()
            onEnd()
        }
        start { writer.receive($0) }
        return stream
    }

    private func watch() async {
        while true {
            do { try await clock.sleep(for: Self.patience) } catch { return }
            guard clock.now - progress.withLock({ $0 }) >= Self.patience else { continue }
            output.finish(throwing: SpeechSourceError.timedOut)
            return
        }
    }

    private init(_ output: AsyncThrowingStream<[Float], any Error>.Continuation, sampleRate: Double,
                 clock: any DictationClock) {
        self.output = output
        self.clock = clock
        let format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: 1)!
        resampler = .init(uncheckedState: SpeechResampler(to: format))
        let now = clock.now
        progress.withLock { $0 = now }
    }

    private func receive(_ buffer: AVAudioBuffer) {
        let now = clock.now
        progress.withLock { $0 = now }
        do {
            guard let buffer = buffer as? AVAudioPCMBuffer, buffer.frameLength > 0 else {
                let rest = try resampler.withLockUnchecked { try $0.flush() }
                if !rest.isEmpty { output.yield(rest) }
                output.finish()
                return
            }
            let samples = try resampler.withLockUnchecked { try $0.convert(buffer) }
            if !samples.isEmpty { output.yield(samples) }
        } catch { output.finish(throwing: error) }
    }
}
