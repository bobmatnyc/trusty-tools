import Accelerate
import AVFAudio
import os

/// A short render history for residual echo that survives VoiceProcessingIO.
/// Compare waveforms independently of the transcript or the device's gain.
final class PlaybackEchoReference: Sendable {
    private static let rate = 4_000.0
    private struct History {
        var samples = [Float](repeating: 0, count: 3200)
        var end: UInt64 = 0
        var count = 0
        var audibleEnd: UInt64 = 0
    }
    private let history = OSAllocatedUnfairLock(initialState: History())

    private static func downsample(_ samples: UnsafePointer<Float>, stride: Int, count: Int, rate: Double) -> [Float] {
        let step = rate / Self.rate
        guard step >= 1 else { return [] }
        return (0..<Int(Double(count) / step)).map { index in
            let start = Int(Double(index) * step)
            let end = Int(Double(index + 1) * step)
            var sum: Float = 0
            for i in start..<end { sum += samples[i * stride] }
            return sum / Float(end - start)
        }
    }

    func rendered(_ buffer: AVAudioPCMBuffer, at time: AVAudioTime) {
        guard time.isHostTimeValid, let channel = buffer.floatChannelData?[0] else { return }
        let part = Self.downsample(channel, stride: buffer.stride, count: Int(buffer.frameLength), rate: buffer.format.sampleRate)
        let end = time.hostTime + AVAudioTime.hostTime(forSeconds: Double(buffer.frameLength) / buffer.format.sampleRate)
        let audible = part.contains { abs($0) > 0.001 }
        history.withLock {
            if audible { $0.audibleEnd = end }
            let count = min(part.count, $0.samples.count)
            $0.samples.removeFirst(count)
            $0.samples.append(contentsOf: part.suffix(count))
            $0.count = min($0.count + count, $0.samples.count)
            $0.end = end
        }
    }

    func recentSamples(at time: AVAudioTime) -> [Float]? {
        guard time.isHostTimeValid else { return nil }
        return history.withLock {
            guard $0.count >= 80, $0.audibleEnd > 0, time.hostTime < $0.audibleEnd + AVAudioTime.hostTime(forSeconds: 0.35) else { return nil }
            let delta = Double(time.hostTime) - Double($0.end)
            guard abs(delta) < Double(AVAudioTime.hostTime(forSeconds: 0.8)) else { return nil }
            return Array($0.samples.suffix($0.count))
        }
    }

    /// A 20 ms window must be predominantly explained by a delayed copy of the output.
    /// Uncorrelated speech, including simultaneous speech, passes through.
    static func attenuate(_ buffer: AVAudioPCMBuffer, reference: [Float]) {
        guard let channel = buffer.floatChannelData?[0] else { return }
        let count = Int(buffer.frameLength)
        let signal = downsample(channel, stride: buffer.stride, count: count, rate: buffer.format.sampleRate)
        let size = 80
        guard signal.count >= size, reference.count >= size else { return }
        var energy = [Float](repeating: 0, count: reference.count + 1)
        for i in reference.indices { energy[i+1] = energy[i] + reference[i] * reference[i] }
        var dots = [Float](repeating: 0, count: reference.count - size + 1)
        let last = signal.count - size
        for start in Swift.stride(from: 0, to: signal.count, by: size) {
            let offset = min(start, last)
            let window = Array(signal[offset..<offset + size])
            let power = vDSP.sumOfSquares(window)
            guard power > 1e-9 else { continue }
            vDSP_conv(reference, 1, window, 1, &dots, 1, vDSP_Length(dots.count), vDSP_Length(size))
            let matched = dots.indices.contains { i in
                let refPower = energy[i + size] - energy[i]
                return refPower > 1e-7 && dots[i] * dots[i] > 0.55 * power * refPower
            }
            if matched {
                let step = buffer.format.sampleRate / rate
                for i in Int(Double(offset) * step)..<min(count, Int(Double(offset + size) * step)) {
                    channel[i * buffer.stride] = 0
                }
            }
        }
    }
}
