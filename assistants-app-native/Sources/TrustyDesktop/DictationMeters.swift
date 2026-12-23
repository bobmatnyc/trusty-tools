import SwiftUI
import Accelerate

struct MicrophoneSample {
    var rms: Float = 0
    var captured: ContinuousClock.Instant?
    var hasSignal = false
    var voiced: ContinuousClock.Instant?

    mutating func record(_ level: Float, at time: ContinuousClock.Instant) {
        rms = level
        if level > 0.000001 { hasSignal = true }
        captured = time
        if level > 0.012 { voiced = time }
    }

    func intensity(at time: ContinuousClock.Instant) -> Double? {
        guard let captured, captured.duration(to: time) < .seconds(1) else { return nil }
        let decibels = 20 * log10(max(rms, 0.000001))
        return min(1, max(0, Double(decibels + 56) / 50))
    }

    func bars(at time: ContinuousClock.Instant) -> Int? {
        intensity(at: time).map { Int(ceil($0 * 5)) }
    }
}

/// The tap writes short RMS buckets. Views read snapshots without publishing
/// microphone callbacks into the SwiftUI view tree.
struct WaveformHistory {
    private var levels = Array(repeating: 0.0, count: 160)
    private var next = 0
    private var envelope = 0.0
    private var partialPower: Float = 0
    private var partialCount = 0
    private var bucketSize = 0
    private(set) var last: ContinuousClock.Instant?

    mutating func record(_ samples: UnsafePointer<Float>, count: Int, sampleRate: Double, at now: ContinuousClock.Instant) {
        let bucket = max(1, Int(sampleRate * 0.02))
        if bucketSize != bucket {
            partialCount = 0
            partialPower = 0
            bucketSize = bucket
        }
        var offset = 0
        while offset < count {
            let length = min(bucket - partialCount, count - offset)
            var energy: Float = 0
            vDSP_svesq(samples + offset, 1, &energy, vDSP_Length(length))
            partialPower += energy
            partialCount += length
            offset += length
            if partialCount == bucket {
                append(sqrt(partialPower / Float(bucket)), at: now - .seconds(Double(count - offset) / sampleRate))
                partialCount = 0
                partialPower = 0
            }
        }
    }

    mutating func append(_ rms: Float, at time: ContinuousClock.Instant) {
        let db = 20 * log10(max(0.00001, Double(rms)))
        let strength = min(1, max(0, (db + 60) / 48))
        envelope += (strength - envelope) * (strength > envelope ? 0.72 : 0.26)
        levels[next] = envelope
        next = (next + 1) % levels.count
        last = time
    }

    func level(_ position: Double) -> Double {
        let index = max(0, min(Double(levels.count - 1), position * Double(levels.count - 1)))
        let lower = Int(index)
        let a = levels[(next + lower) % levels.count]
        let b = levels[(next + min(lower + 1, levels.count - 1)) % levels.count]
        return a + (b - a) * (index - Double(lower))
    }
}

struct ComposerWaveform<Idle: View>: View {
    let mic: DesktopDictation
    let tint: Color
    let maxHeight: CGFloat
    @ViewBuilder let idle: () -> Idle
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: reduceMotion ? 0.25 : 1.0 / 30)) { _ in
            let history = mic.waveform
            let voice = mic.hasVoiceDetector ? mic.detectedVoice : mic.recentVoice
            let visible = voice.map { $0.duration(to: .now) < .milliseconds(320) } ?? false
            Canvas { context, size in
                let count = 2 * max(1, Int(size.width / 8)) + 1
                let half = count / 2
                var path = Path()
                for i in 0..<count {
                    // Fixed, mirrored positions. The newest audio drives the center.
                    let distance = Double(abs(i - half)) / Double(half)
                    let amplitude = history.level(1 - distance * 0.24) * (1 - distance * distance)
                    let height = max(1.5, amplitude * min(size.height, maxHeight))
                    let rect = CGRect(x: CGFloat(i) * (size.width - 2) / CGFloat(count - 1),
                                      y: (size.height - height) / 2, width: 2, height: height)
                    path.addRoundedRect(in: rect, cornerSize: CGSize(width: 1, height: 1))
                }
                context.fill(path, with: .color(tint))
            }
            .clipped()
            .opacity(visible ? 1 : 0)
            .overlay(alignment: .topLeading) { idle().opacity(visible ? 0 : 1) }
            .animation(reduceMotion ? nil : .easeOut(duration: 0.12), value: visible)
            .accessibilityHidden(!visible)
        }
        .allowsHitTesting(false)
        .accessibilityLabel("Microphone input level")
    }
}
