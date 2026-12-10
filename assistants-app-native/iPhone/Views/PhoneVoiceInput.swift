import Accelerate
import AVFAudio
import Foundation
import os
import Speech
import UIKit

/// Recognition hypotheses stay private until a complete user turn is ready.
struct PhoneVoiceTurn {
    var segments: [String] = []
    var current = ""
    var addressed = false

    var words: String { (segments + [current]).filter { !$0.isEmpty }.joined(separator: " ") }

    private static let address = #"(?i)\b(?:(?:hey|hay)[\s\p{P}]+(?:trust(?:y|ee)|trust[\s\p{P}]+(?:ee|e))\b[\s\p{P}]*)+"#
    private var carriedHey = false
    private var pendingHey: ContinuousClock.Instant?

    mutating func observe(_ text: String, waiting: Bool, final: Bool) -> Bool {
        let now = ContinuousClock.now
        let continuesAddress = waiting && pendingHey.map { $0.duration(to: now) < .seconds(2) } == true
        let hypothesis = (continuesAddress || carriedHey) ? "Hey " + text : text
        let options: String.CompareOptions = waiting || addressed ? [.regularExpression] : [.regularExpression, .anchored]
        let prefix = hypothesis.range(of: Self.address, options: options)
        let found = prefix != nil
        let remainder = prefix.map { String(hypothesis[$0.upperBound...]) } ?? text
        if waiting && !found {
            // On-device partials can replace “Hey” with “Trustee” before the
            // recognizer sends a final result. Keep only a recent trailing cue.
            if !text.isEmpty {
                pendingHey = text.range(of: #"(?i)\b(?:hey|hay)[\s\p{P}]*$"#, options: .regularExpression) == nil ? nil : now
            }
            return false
        }
        pendingHey = nil
        if found {
            addressed = true
            carriedHey = carriedHey || continuesAddress
        }
        let clean = remainder.trimmingCharacters(in: .whitespacesAndNewlines)
        if !clean.isEmpty || (!final && !addressed) { current = clean }
        if final {
            if !current.isEmpty { segments.append(current) }
            current = ""
            addressed = false
            carriedHey = false
        }
        return found
    }

    static func removingClip(_ text: String, phrase: String, after prefix: String) -> String {
        guard text.hasPrefix(prefix) else { return text }
        let tail = String(text.dropFirst(prefix.count))
        let pattern = #"(?i)\b"# + NSRegularExpression.escapedPattern(for: phrase)
            .replacingOccurrences(of: "'", with: "['’]?") + #"\b[,.!?]?"#
        guard let range = tail.range(of: pattern, options: .regularExpression) else { return text }
        return (prefix + tail.replacingCharacters(in: range, with: ""))
            .split(whereSeparator: { $0.isWhitespace }).joined(separator: " ")
    }

    static func matchesPlayback(_ text: String, reference: String) -> Bool {
        let words = text.lowercased().split { !$0.isLetter && !$0.isNumber }
        let echo = reference.lowercased().split { !$0.isLetter && !$0.isNumber }
        guard !words.isEmpty, words.count <= echo.count else { return false }
        return (0...(echo.count - words.count)).contains { offset in
            echo[offset..<(offset + words.count)].elementsEqual(words)
        }
    }
}

/// The render callback never sends PCM buffers or recognition hypotheses to SwiftUI.
final class PhoneVoiceInput: @unchecked Sendable {
    struct Reading { var level: Double = 0; var voiced: ContinuousClock.Instant? }
    private struct State {
        var request: SFSpeechAudioBufferRecognitionRequest?
        var reading = Reading()
        var monitorPlayback = false
        var voicedSeconds = 0.0
        var recent: [AVAudioPCMBuffer] = []
    }
    private let state = OSAllocatedUnfairLock(uncheckedState: State())

    func receive(_ buffer: AVAudioPCMBuffer) {
        guard let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return }
        var rms: Float = 0
        vDSP_rmsqv(samples, vDSP_Stride(buffer.stride), &rms, vDSP_Length(buffer.frameLength))
        state.withLockUnchecked { entry in
            if entry.monitorPlayback {
                if let copy = buffer.copy() as? AVAudioPCMBuffer {
                    entry.recent.append(copy)
                    if entry.recent.count > 18 { entry.recent.removeFirst() }
                }
                let duration = Double(buffer.frameLength) / buffer.format.sampleRate
                entry.voicedSeconds = rms > 0.012 ? entry.voicedSeconds + duration : 0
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
            $0.monitorPlayback = false
            $0.voicedSeconds = 0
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
            $0.voicedSeconds = 0
            $0.monitorPlayback = enabled
        }
    }

    var nearSpeech: Bool { state.withLockUnchecked { $0.voicedSeconds >= 0.06 } }
    var reading: Reading { state.withLockUnchecked { $0.reading } }
}

/// AVAudioSession activation can wait on the hardware. Serialize it away from
/// the UI, and let a cancelled capture release only its own activation.
final class PhoneAudioRoute: @unchecked Sendable {
    static let shared = PhoneAudioRoute()
    private let queue = DispatchQueue(label: LocalIdentifiers.service("phone-audio-route"), qos: .userInitiated)
    private var owner: UUID? // accessed only on queue

    @MainActor func activate(for id: UUID) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
            queue.async { [self] in
                let session = AVAudioSession.sharedInstance()
                do {
                    try session.setCategory(.playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetoothHFP])
                    try? session.setAllowHapticsAndSystemSoundsDuringRecording(false)
                    guard session.isInputAvailable else {
                        throw ChatError("No microphone is available. Connect an audio input and try again.")
                    }
                    try session.setActive(true)
                    owner = id
                    // Reading engine.inputNode instantiates RemoteIO. Check the active route first.
                    guard session.isInputAvailable, !session.currentRoute.inputs.isEmpty,
                          session.inputNumberOfChannels > 0, session.sampleRate.isFinite, session.sampleRate > 0 else {
                        throw ChatError("No active microphone input was found. Check your audio input and try again.")
                    }
                    continuation.resume()
                } catch {
                    if owner == id {
                        try? session.setActive(false, options: .notifyOthersOnDeactivation)
                        owner = nil
                    }
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    func release(_ id: UUID) {
        queue.async { [self] in
            guard owner == id else { return }
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            owner = nil
        }
    }
}
