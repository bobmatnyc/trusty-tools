import Accelerate
import Foundation

/// Why: two sounds of the same loudness must look different.
/// What: keeps the last 1024 samples and measures them after each 512 new ones: loudness, the shares of low,
/// middle and high sound, and sudden starts. All working memory is made once. Of a very long buffer only
/// the newest 32,768 samples count, so one call never does more than 64 transforms.
/// Test: `SoundAnalyzerTests`
public final class SoundAnalyzer {
    static let size = 1024, hop = 512, mostSamples = 32_768
    private static let bits = vDSP_Length(10)

    private let setup = vDSP_create_fftsetup(SoundAnalyzer.bits, FFTRadix(kFFTRadix2))
    private let window = vDSP.window(ofType: Float.self, usingSequence: .hanningDenormalized,
                                     count: SoundAnalyzer.size, isHalfWindow: false)
    private var ring = [Float](repeating: 0, count: SoundAnalyzer.size)
    private var next = 0, waiting = 0
    private var input = [Float](repeating: 0, count: SoundAnalyzer.size)
    private var real = [Float](repeating: 0, count: SoundAnalyzer.size / 2)
    private var imaginary = [Float](repeating: 0, count: SoundAnalyzer.size / 2)
    private var power = [Float](repeating: 0, count: SoundAnalyzer.size / 2)
    /// The loudness that the ear is used to; a sound far above it is sudden.
    private var usual = 0.0

    public init() {}

    deinit { vDSP_destroy_fftsetup(setup) }

    /// The frames that these samples complete. A rest waits for the next call.
    public func frames(of samples: UnsafeBufferPointer<Float>, rate: Double) -> [SoundFrame] {
        guard rate.isFinite, rate > 0 else { return [] }
        var frames: [SoundFrame] = []
        for sample in samples.suffix(Self.mostSamples) {
            ring[next] = sample
            next = (next + 1) % Self.size
            waiting += 1
            if waiting == Self.hop {
                waiting = 0
                frames.append(frame(rate))
            }
        }
        return frames
    }

    private func frame(_ rate: Double) -> SoundFrame {
        // Oldest first; `next` is the place of the oldest sample.
        var energy: Float = 0
        for index in 0..<Self.size {
            let sample = ring[(next + index) % Self.size]
            input[index] = sample * window[index]
            if index >= Self.size - Self.hop { energy += sample * sample }
        }
        let rms = (energy / Float(Self.hop)).squareRoot()
        let level: Float = rms.isFinite ? min(max((20 * log10(max(rms, 0.000_001)) + 50) / 50, 0), 1) : 0
        let shares = shares(rate), seconds = Double(Self.hop) / rate
        let loudness = SoundPicture.loudness(level)
        let attack = min(max((loudness - usual - 0.15) / 0.35, 0), 1)
        usual += (loudness - usual) * (1 - exp(-seconds / 0.058))
        return SoundFrame(level: level, low: Float(shares.x), mid: Float(shares.y), high: Float(shares.z),
                          attack: Float(attack), seconds: seconds)
    }

    /// Below 500 Hz, up to 2.5 kHz, up to 8 kHz. Speech gets weaker with the frequency, so each frequency
    /// counts with its square; without this every voice would be low.
    private func shares(_ rate: Double) -> SIMD3<Double> {
        guard let setup else { return SIMD3<Double>(0, 1, 0) }
        let half = Self.size / 2
        real.withUnsafeMutableBufferPointer { real in
            imaginary.withUnsafeMutableBufferPointer { imaginary in
                guard let realStart = real.baseAddress, let imaginaryStart = imaginary.baseAddress else { return }
                var split = DSPSplitComplex(realp: realStart, imagp: imaginaryStart)
                input.withUnsafeBytes { bytes in
                    guard let pairs = bytes.bindMemory(to: DSPComplex.self).baseAddress else { return }
                    vDSP_ctoz(pairs, 2, &split, 1, vDSP_Length(half))
                }
                vDSP_fft_zrip(setup, &split, 1, Self.bits, FFTDirection(kFFTDirection_Forward))
                vDSP_zvmags(&split, 1, &power, 1, vDSP_Length(half))
            }
        }
        var sums = SIMD3<Double>.zero
        // Place 0 holds the constant part and the highest frequency together, so it is left out.
        for index in 1..<half {
            let frequency = Double(index) * rate / Double(Self.size)
            guard frequency >= 60 else { continue }
            guard frequency <= 8000 else { break }
            let band = frequency < 500 ? 0 : frequency < 2500 ? 1 : 2
            sums[band] += Double(power[index]) * frequency * frequency
        }
        let total = sums.sum()
        return total.isFinite && total > 0 ? sums / total : SIMD3<Double>(0, 1, 0)
    }
}
