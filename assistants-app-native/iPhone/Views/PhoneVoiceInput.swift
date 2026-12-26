import Accelerate
import AVFAudio
import Foundation
import os
import Speech

/// The render callback never sends PCM buffers or recognition hypotheses to SwiftUI.
///
/// #14218: from the first buffer to `finish`, every buffer goes to a request: to the active one, or, while
/// there is none, into `recent`, which the next request gets first.
final class PhoneVoiceInput: @unchecked Sendable {
    struct Reading {
        var level: Double = 0
        /// The last loud sound.
        var voiced: ContinuousClock.Instant?
        /// The start of the first faint and of the first loud sound since listening began.
        var sounded: ContinuousClock.Instant?, loud: ContinuousClock.Instant?
    }
    /// What has arrived since `open`. `signal` is sound that is not digital silence, as a Bluetooth input may send at first.
    enum Arrival { case nothing, silence, signal }

    private struct State {
        var request: SFSpeechAudioBufferRecognitionRequest?
        var requestID = UUID()
        var reading = Reading()
        var gate = PhoneInterruptionGate()
        var arrival = Arrival.nothing
        /// Buffers without a request are kept for the next one.
        var holds = true
        var recent = PhoneAudioTail(limit: 10)
        /// The last second given to the running request.
        var given = PhoneAudioTail(limit: 1)
        var requestHasText = false
    }
    private let state = OSAllocatedUnfairLock(uncheckedState: State())

    func receive(_ buffer: AVAudioPCMBuffer) {
        guard let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return }
        var rms: Float = 0
        vDSP_rmsqv(samples, vDSP_Stride(buffer.stride), &rms, vDSP_Length(buffer.frameLength))
        state.withLockUnchecked { entry in
            if entry.arrival != .signal { entry.arrival = rms > 0.000_001 ? .signal : .silence }
            let confirming = entry.gate.retainForRecognition(rms: rms, seconds: Double(buffer.frameLength) / buffer.format.sampleRate)
            guard entry.request != nil || entry.holds || confirming else { return }
            if let copy = buffer.copy() as? AVAudioPCMBuffer {
                if entry.request == nil { entry.recent.append(copy) } else { entry.given.append(copy) }
            }
            guard entry.request != nil || entry.holds else { return }
            entry.request?.append(buffer)
            let value = min(1, max(0, (20 * log10(max(0.00001, Double(rms))) + 58) / 42))
            entry.reading.level += (value - entry.reading.level) * (value > entry.reading.level ? 0.5 : 0.18)
            let now = ContinuousClock.now, start = now - .seconds(Double(buffer.frameLength) / buffer.format.sampleRate)
            if rms > 0.003, entry.reading.sounded == nil { entry.reading.sounded = start }
            if rms > 0.008 {
                if entry.reading.loud == nil { entry.reading.loud = start }
                entry.reading.voiced = now
            }
        }
    }

    /// A new microphone start.
    func open() {
        state.withLockUnchecked { $0 = State() }
    }

    /// `request` takes over in one step: no buffer comes between it and the one before.
    /// With `last`, it also gets the last seconds given to the one before, and the marks of what was heard start
    /// afresh; a loud sound that came in this very moment stays.
    func activate(_ request: SFSpeechAudioBufferRecognitionRequest, id: UUID = UUID(), last: Double? = nil) {
        state.withLockUnchecked {
            if let last, $0.request != nil { // Else `recent` holds newer sound, perhaps with the reply's tail: its mark stays.
                $0.recent = $0.given.with(limit: last).with(limit: $0.recent.limit)
                $0.reading.sounded = $0.reading.loud
            }
            for buffer in $0.recent.buffers { request.append(buffer) }
            if !$0.holds { $0.reading = Reading() }
            $0.given = $0.recent.with(limit: $0.given.limit)
            $0.recent.removeAll()
            $0.gate.monitor(false)
            $0.request = request
            $0.requestID = id
            $0.holds = true
            $0.requestHasText = false
        }
    }

    /// The recognizer reported for request `id`; runs on its queue, so nothing waits for the main thread.
    /// After an end the next buffers are kept. When it ended without any text, its last second is kept too:
    /// it may hold the start of new words.
    func reported(_ id: UUID, text: Bool, ended: Bool) {
        state.withLockUnchecked {
            guard let running = $0.request, $0.requestID == id else { return }
            $0.requestHasText = $0.requestHasText || text
            guard ended else { return }
            running.endAudio()
            $0.request = nil
            if !$0.requestHasText { $0.recent = $0.given.with(limit: $0.recent.limit) }
        }
    }

    /// Ends listening: later buffers are dropped.
    func finish() {
        state.withLockUnchecked {
            $0.request?.endAudio()
            $0.request = nil
            $0.holds = false
            $0.recent.removeAll()
            $0.given.removeAll()
        }
    }

    func monitor(_ enabled: Bool) {
        state.withLockUnchecked {
            $0.recent.removeAll()
            $0.gate.monitor(enabled)
        }
    }

    func didPause(tail: Double) {
        state.withLockUnchecked {
            $0.recent.removeAll()
            $0.gate.didPause(tail: tail)
        }
    }
    var arrival: Arrival { state.withLockUnchecked { $0.arrival } }
    var confirmed: Bool { state.withLockUnchecked { $0.gate.confirmed } }
    var reading: Reading { state.withLockUnchecked { $0.reading } }
}

/// The newest buffers, up to `limit` seconds.
struct PhoneAudioTail {
    let limit: Double
    private(set) var buffers: [AVAudioPCMBuffer] = []
    private var seconds = 0.0

    init(limit: Double) { self.limit = limit }

    private static func length(_ buffer: AVAudioPCMBuffer) -> Double {
        Double(buffer.frameLength) / buffer.format.sampleRate
    }

    mutating func append(_ buffer: AVAudioPCMBuffer) {
        buffers.append(buffer)
        seconds += Self.length(buffer)
        while seconds > limit + 0.000_1, buffers.count > 1 { seconds -= Self.length(buffers.removeFirst()) }
    }

    func with(limit: Double) -> PhoneAudioTail {
        var tail = PhoneAudioTail(limit: limit)
        for buffer in buffers { tail.append(buffer) }
        return tail
    }

    mutating func removeAll() {
        buffers.removeAll(keepingCapacity: true)
        seconds = 0
    }
}
