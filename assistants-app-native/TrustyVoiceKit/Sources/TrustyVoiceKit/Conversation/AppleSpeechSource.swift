import AVFAudio
import Foundation
import os

/// Why: an app without a voice of its own can speak with the system's, on the device and offline.
/// What: `AVSpeechSynthesizer` audio for `locale` in the best installed voice (`AppleVoice`), chosen again for each
/// part, as samples; it never plays anything itself. A locale
/// without a voice throws `SpeechSourceError.noVoice`, and 10 s without a buffer or an end throw `.timedOut`.
/// Creating it does nothing.
/// Test: `theRealVoiceEndsSoonAfterItsSound`, `AppleSpeechEndTests`; how the voices sound needs a device.
public final class AppleSpeechSource: SpeechSource {
    public let sampleRate = 24_000.0
    private let locale: Locale

    public init(locale: Locale) { self.locale = locale }

    public func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        guard let voice = AppleVoice.system(for: locale) else {
            return AsyncThrowingStream { $0.finish(throwing: SpeechSourceError.noVoice) }
        }
        let utterance = AVSpeechUtterance(string: text)
        utterance.voice = voice
        return SynthesisJob.stream(utterance, with: AVSpeechSynthesizer(), sampleRate: sampleRate, clock: SystemDictationClock())
    }
}

/// Why: the synthesizer does not keep its delegate alive and does not clear a freed one. After a stop it can still call it.
/// What: keeps the synthesizer until the stream has ended, and is its delegate for as long as the synthesizer lives.
/// Test: `aCancelledReaderStopsTheVoiceOnce`, `bothSignsEndTheStreamOnce`, `theRealVoiceSurvivesAStopInTheMiddle`
final class SynthesisJob: NSObject, AVSpeechSynthesizerDelegate, @unchecked Sendable {
    private let synthesizer: OSAllocatedUnfairLock<AVSpeechSynthesizer?>
    private let writer = OSAllocatedUnfairLock<SynthesisWriter?>(initialState: nil)

    /// The synthesizer must be a new one: it speaks nothing but this utterance.
    static func stream(_ utterance: AVSpeechUtterance, with synthesizer: AVSpeechSynthesizer, sampleRate: Double,
                       clock: any DictationClock) -> AsyncThrowingStream<[Float], any Error> {
        let job = SynthesisJob(synthesizer)
        return SynthesisWriter.stream(sampleRate: sampleRate, clock: clock, onEnd: { job.end() }) {
            job.start(utterance, $0)
        }
    }

    private init(_ synthesizer: AVSpeechSynthesizer) {
        self.synthesizer = .init(uncheckedState: synthesizer)
        super.init()
    }

    private func start(_ utterance: AVSpeechUtterance, _ writer: SynthesisWriter) {
        self.writer.withLock { $0 = writer }
        let synthesizer = self.synthesizer.withLockUnchecked { $0 }
        guard let synthesizer else { return }
        // The synthesizer owns its delegate. `end` breaks the circle.
        objc_setAssociatedObject(synthesizer, Unmanaged.passUnretained(self).toOpaque(), self, .OBJC_ASSOCIATION_RETAIN)
        synthesizer.delegate = self
        synthesizer.write(utterance) { @Sendable buffer in writer.receive(buffer) }
    }

    private func end() {
        let ended = synthesizer.withLockUnchecked { state in
            defer { state = nil }
            return state
        }
        guard let ended else { return }
        ended.stopSpeaking(at: .immediate)
        // This can run inside a call of the synthesizer to its delegate, on the main thread. It must outlive that call.
        nonisolated(unsafe) let last = ended
        DispatchQueue.main.async { withExtendedLifetime(last) {} }
    }

    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        writer.withLock { $0 }?.ended()
    }
    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        writer.withLock { $0 }?.cancelled()
    }
}

/// Why: the synthesizer chooses its own format. It marks the end with didFinish; on iOS 27.3 it sends no empty buffer.
/// What: converts its buffers to one format and finishes the stream at the first end sign: an empty buffer (`receive`) or
/// didFinish (`SynthesisJob`). Both call `ended`. A text that the system loses gives one frame and didFinish, so one frame
/// is no sound: without a longer buffer the stream ends empty. The system can also fail without a word, and a cancel is no
/// end; then `patience` after the last buffer the stream throws.
/// Test: `AppleSpeechEndTests`, `synthesizerBuffersBecomeOneStream`, `aSilentSynthesizerTimesOut`
final class SynthesisWriter: @unchecked Sendable {
    private let output: AsyncThrowingStream<[Float], any Error>.Continuation
    private struct Sound {
        var resampler: SpeechResampler
        /// Samples from before the first buffer of more than one frame.
        var held: [Float] = []
        var isReal = false
        var isOver = false
    }
    /// Samples are passed on inside the lock, so none can follow the end.
    private let sound: OSAllocatedUnfairLock<Sound>
    private let progress = OSAllocatedUnfairLock(initialState: Duration.zero)
    private let clock: any DictationClock
    static let patience = Duration.seconds(10)

    /// `start` begins the work that calls the writer. `onEnd` runs once, also after a cancel.
    static func stream(sampleRate: Double, clock: any DictationClock, onEnd: @escaping @Sendable () -> Void,
                       start: (SynthesisWriter) -> Void)
        -> AsyncThrowingStream<[Float], any Error> {
        let (stream, output) = AsyncThrowingStream.makeStream(of: [Float].self, throwing: (any Error).self)
        let writer = SynthesisWriter(output, sampleRate: sampleRate, clock: clock)
        let watch = Task { await writer.watch() }
        output.onTermination = { _ in
            watch.cancel()
            onEnd()
        }
        start(writer)
        return stream
    }

    private func watch() async {
        while true {
            let rest = progress.withLock { $0 } + Self.patience - clock.now
            guard rest > .zero else { return output.finish(throwing: SpeechSourceError.timedOut) }
            do { try await clock.sleep(for: rest) } catch { return }
        }
    }

    private init(_ output: AsyncThrowingStream<[Float], any Error>.Continuation, sampleRate: Double,
                 clock: any DictationClock) {
        self.output = output
        self.clock = clock
        let format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: 1)!
        sound = .init(uncheckedState: Sound(resampler: SpeechResampler(to: format)))
        let now = clock.now
        progress.withLock { $0 = now }
    }

    func receive(_ buffer: AVAudioBuffer) {
        let now = clock.now
        progress.withLock { $0 = now }
        guard let buffer = buffer as? AVAudioPCMBuffer, buffer.frameLength > 0 else { return ended() }
        do {
            try sound.withLockUnchecked { sound in
                guard !sound.isOver else { return }
                let samples = try sound.resampler.convert(buffer)
                sound.held += samples
                if buffer.frameLength > 1 { sound.isReal = true }
                guard sound.isReal, !sound.held.isEmpty else { return }
                output.yield(sound.held)
                sound.held = []
            }
        } catch { output.finish(throwing: error) }
    }

    /// The one normal end. Only its first call counts, and none after `cancelled`. The stream finishes outside the lock,
    /// because that stops the synthesizer, which can call `cancelled` at once.
    func ended() {
        do {
            let isFirst = try sound.withLockUnchecked { sound -> Bool in
                guard !sound.isOver else { return false }
                sound.isOver = true
                let rest = try sound.resampler.flush()
                if sound.isReal, !rest.isEmpty { output.yield(rest) }
                return true
            }
            if isFirst { output.finish() }
        } catch { output.finish(throwing: error) }
    }

    /// The system stopped the voice. No later sign is a normal end, so the stream times out.
    func cancelled() { sound.withLockUnchecked { $0.isOver = true } }
}
