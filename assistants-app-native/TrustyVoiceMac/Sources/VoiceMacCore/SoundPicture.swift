import Foundation
import Observation

/// What the picture needs of a short piece of sound. No sound can be made from it again.
public struct SoundFrame: Equatable, Sendable {
    /// -50 dB is 0, 0 dB is 1.
    public var level: Float
    /// The shares of the sound below 500 Hz, up to 2.5 kHz and above it.
    public var low: Float, mid: Float, high: Float
    /// 0...1, how suddenly the sound became louder.
    public var attack: Float
    /// How much sound this is.
    public var seconds: Double

    public init(level: Float, low: Float = 0, mid: Float = 1, high: Float = 0, attack: Float = 0, seconds: Double = 0.025) {
        self.level = level
        self.low = low
        self.mid = mid
        self.high = high
        self.attack = attack
        self.seconds = seconds
    }
}

/// Why: the views draw many times between two buffers and must not add everything up each time.
/// What: the last 128 frames with running sums, made once per buffer. Invalid values become silence.
/// Test: `StandingWaveTests`
public struct SoundPicture: Sendable {
    static let limit = 128

    public let frames: [SoundFrame]
    /// When the last frames arrived; the wave lies down when no more come.
    public let arrival: Date
    /// True when all frames are silence, so that nothing has to move.
    public let isSilent: Bool
    /// Running sums of loudness, and of loudness times the shares low, mid and high.
    let sums: [SIMD4<Double>]
    let attacks: [Double]
    /// Seconds of one frame, and of the frames that arrived together last.
    let step: Double, batch: Double

    /// `newest`: how many of the frames arrived together last.
    public init(_ all: [SoundFrame] = [], newest: Int = 0, arrival: Date = .distantPast) {
        let frames = Array(all.suffix(Self.limit))
        let seconds = frames.last?.seconds ?? 0
        step = seconds.isFinite && seconds > 0 ? min(max(seconds, 0.001), 0.5) : 0.025
        batch = Double(min(max(newest, 0), frames.count)) * step
        var sums: [SIMD4<Double>] = [.zero]
        for frame in frames {
            let loudness = Self.loudness(frame.level), shares = Self.shares(frame)
            let weighted = SIMD4<Double>(1, shares.x, shares.y, shares.z) * loudness
            sums.append(sums[sums.count - 1] + weighted)
        }
        self.frames = frames
        self.arrival = arrival
        self.sums = sums
        isSilent = sums[sums.count - 1].x == 0
        attacks = frames.map { Self.unit($0.attack) }
    }

    /// Without new frames the wave is flat after this time.
    public var restAge: Double { batch + StandingWave.reserve + StandingWave.longest }

    /// Room noise, below about -44 dB, is 0; the loudest sound is 1. The scale is fixed, so it never jumps.
    static func loudness(_ level: Float) -> Double {
        level.isFinite ? min(max((Double(level) - 0.11) / 0.89, 0), 1) : 0
    }

    /// The shares with the sum 1. Without a usable share all is in the middle.
    private static func shares(_ frame: SoundFrame) -> SIMD3<Double> {
        let shares = SIMD3<Double>(unit(frame.low), unit(frame.mid), unit(frame.high)), total = shares.sum()
        return total > 0 ? shares / total : SIMD3<Double>(0, 1, 0)
    }

    private static func unit(_ value: Float) -> Double { value.isFinite ? min(max(Double(value), 0), 1) : 0 }
}

/// Why: the round and the wide view show the same sound.
/// What: holds the present picture. `DictationController` fills and clears it.
/// Test: `DictationControllerTests`
@MainActor @Observable public final class ScopeModel {
    public private(set) var picture = SoundPicture()

    public init() {}

    public func receive(_ frames: [SoundFrame], at arrival: Date = .now) {
        picture = SoundPicture(picture.frames + frames, newest: frames.count, arrival: arrival)
    }

    public func clear() { picture = SoundPicture() }
}
