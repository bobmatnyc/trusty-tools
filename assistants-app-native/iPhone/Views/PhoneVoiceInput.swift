import Accelerate
import AVFAudio
import Foundation
import os
import Speech

/// The render callback never sends PCM buffers or recognition hypotheses to SwiftUI.
final class PhoneVoiceInput: @unchecked Sendable {
    struct Reading { var level: Double = 0; var voiced: ContinuousClock.Instant? }
    private struct State {
        var request: SFSpeechAudioBufferRecognitionRequest?
        var reading = Reading()
        var gate = PhoneInterruptionGate()
        var recent: [AVAudioPCMBuffer] = []
    }
    private let state = OSAllocatedUnfairLock(uncheckedState: State())

    func receive(_ buffer: AVAudioPCMBuffer) {
        guard let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return }
        var rms: Float = 0
        vDSP_rmsqv(samples, vDSP_Stride(buffer.stride), &rms, vDSP_Length(buffer.frameLength))
        state.withLockUnchecked { entry in
            if entry.gate.retainForRecognition(rms: rms, seconds: Double(buffer.frameLength) / buffer.format.sampleRate) {
                if let copy = buffer.copy() as? AVAudioPCMBuffer {
                    entry.recent.append(copy)
                    if entry.recent.count > 18 { entry.recent.removeFirst() }
                }
            }
            guard let request = entry.request else { return }
            request.append(buffer)
            let value = min(1, max(0, (20 * log10(max(0.00001, Double(rms))) + 58) / 42))
            entry.reading.level += (value - entry.reading.level) * (value > entry.reading.level ? 0.5 : 0.18)
            if rms > 0.008 { entry.reading.voiced = .now }
        }
    }

    func activate(_ request: SFSpeechAudioBufferRecognitionRequest) {
        state.withLockUnchecked {
            for buffer in $0.recent { request.append(buffer) }
            $0.recent.removeAll(keepingCapacity: true)
            $0.gate.monitor(false)
            $0.request = request
            $0.reading = Reading()
        }
    }

    func finish() {
        state.withLockUnchecked { $0.request?.endAudio(); $0.request = nil }
    }

    func monitor(_ enabled: Bool) {
        state.withLockUnchecked {
            $0.recent.removeAll(keepingCapacity: true)
            $0.gate.monitor(enabled)
        }
    }

    func didPause(tail: Double) {
        state.withLockUnchecked {
            $0.recent.removeAll(keepingCapacity: true)
            $0.gate.didPause(tail: tail)
        }
    }
    var confirmed: Bool { state.withLockUnchecked { $0.gate.confirmed } }
    var reading: Reading { state.withLockUnchecked { $0.reading } }
}
