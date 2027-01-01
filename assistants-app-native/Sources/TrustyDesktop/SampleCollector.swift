import AVFAudio
import os

/// Why: a speech model needs the whole recording at once, as 16 kHz mono (#14631).
/// What: takes the buffers that Apple's request would get, converts them and keeps them in memory, up to
/// `limit` samples. One collector serves a whole dictation, also when the capture changes its route, so
/// nothing from the first buffer on is dropped. `take` hands the samples over once and keeps none.
/// Test: `SampleCollectorTests`.
final class SampleCollector: Sendable {
    static let rate = 16_000.0
    static let format = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 1)!

    private struct State {
        var samples: [Float] = []
        var converter: AVAudioConverter?
        var closed = false
        var broken = false
    }
    private let state = OSAllocatedUnfairLock(uncheckedState: State())
    private let limit: Int

    init(limit: Duration) { self.limit = Int(limit / Duration.seconds(1) * Self.rate) }

    var isFull: Bool { state.withLockUnchecked { $0.samples.count >= limit } }

    /// Called on the capture's queue with mono Float32.
    func add(_ buffer: AVAudioPCMBuffer) {
        state.withLockUnchecked { state in
            guard !state.closed, state.samples.count < limit else { return }
            if buffer.format.sampleRate == Self.rate {
                Self.flush(&state)
                Self.append(buffer, to: &state.samples)
            } else {
                if state.converter?.inputFormat != buffer.format {
                    Self.flush(&state)
                    state.converter = AVAudioConverter(from: buffer.format, to: Self.format)
                }
                Self.convert(buffer, &state)
            }
            if state.samples.count > limit { state.samples.removeLast(state.samples.count - limit) }
        }
    }

    /// The recording, and false when a part of it could not be converted. Later buffers are ignored.
    func take() -> (samples: [Float], complete: Bool) {
        state.withLockUnchecked { state in
            if !state.closed { Self.flush(&state) }
            state.closed = true
            var samples: [Float] = []
            swap(&samples, &state.samples)
            if samples.count > limit { samples.removeLast(samples.count - limit) }
            return (samples, !state.broken)
        }
    }

    /// The converter holds back its last few milliseconds until it is told that the input ended.
    private static func flush(_ state: inout State) {
        guard state.converter != nil else { return }
        convert(nil, &state)
        state.converter = nil
    }

    /// Hands one buffer to the converter's callback, which runs inside `convert`.
    private final class Input: @unchecked Sendable {
        var buffer: AVAudioPCMBuffer?
        init(_ buffer: AVAudioPCMBuffer?) { self.buffer = buffer }
    }

    private static func convert(_ buffer: AVAudioPCMBuffer?, _ state: inout State) {
        guard let converter = state.converter else { state.broken = true; return }
        let input = Input(buffer), ends = buffer == nil
        while true {
            guard let output = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 4096) else { state.broken = true; return }
            var problem: NSError?
            let status = converter.convert(to: output, error: &problem) { _, status in
                guard let next = input.buffer else {
                    status.pointee = ends ? .endOfStream : .noDataNow
                    return nil
                }
                input.buffer = nil
                status.pointee = .haveData
                return next
            }
            guard status != .error, problem == nil else { state.broken = true; return }
            append(output, to: &state.samples)
            if status != .haveData || output.frameLength == 0 { return }
        }
    }

    private static func append(_ buffer: AVAudioPCMBuffer, to samples: inout [Float]) {
        guard let data = buffer.floatChannelData?[0] else { return }
        samples.append(contentsOf: UnsafeBufferPointer(start: data, count: Int(buffer.frameLength)))
    }
}
