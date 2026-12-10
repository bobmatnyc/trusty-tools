import Accelerate
import AVFAudio
import Foundation
import Observation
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

    static func matchesPlayback(_ text: String, reference: String) -> Bool {
        let words = text.lowercased().split { !$0.isLetter && !$0.isNumber }
        let echo = reference.lowercased().split { !$0.isLetter && !$0.isNumber }
        guard !words.isEmpty, words.count <= echo.count else { return false }
        return (0...(echo.count - words.count)).contains { offset in
            echo[offset..<(offset + words.count)].elementsEqual(words)
        }
    }
}

/// Only frames captured after the paused output has drained are eligible for recognition.
struct PhoneInterruptionGate {
    enum Phase { case off, playing, draining, confirming }
    private(set) var phase = Phase.off
    private var remaining = 0.0
    private var voiced = 0.0
    var confirmed: Bool { phase == .confirming && voiced >= 0.12 }

    mutating func monitor(_ enabled: Bool) {
        phase = enabled ? .playing : .off
        voiced = 0
    }

    mutating func didPause(tail: Double) {
        phase = .draining
        remaining = tail
        voiced = 0
    }

    mutating func retainForRecognition(rms: Float, seconds: Double) -> Bool {
        switch phase {
        case .off, .playing: return false
        case .draining:
            remaining -= seconds
            if remaining <= 0 { phase = .confirming }
            return false
        case .confirming:
            voiced = rms > 0.012 ? voiced + seconds : 0
            return true
        }
    }
}

/// The render callback never sends PCM buffers or recognition hypotheses to SwiftUI.
private final class PhoneVoiceInput: @unchecked Sendable {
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

/// AVAudioSession activation can wait on the hardware. Serialize it away from
/// the UI, and let a cancelled capture release only its own activation.
private final class PhoneAudioRoute: @unchecked Sendable {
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
                    try session.setActive(true)
                    owner = id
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

@MainActor @Observable
final class PhoneVoice {
    enum Mode { case off, dictation, standby, awake, muted }
    private(set) var mode: Mode = .off
    private(set) var listening = false
    private(set) var detectsVoice = false
    private(set) var level = 0.0
    private(set) var issue: String?
    private(set) var requesting = false
    private(set) var lastUtteranceEnd: ContinuousClock.Instant?
    @ObservationIgnored var onUtterance: ((String) -> Void)?
    @ObservationIgnored var onSpeechEnding: (() -> Void)?
    @ObservationIgnored private var preparedAt: ContinuousClock.Instant?
    @ObservationIgnored var onPlaybackPause: ((Bool) -> Void)?
    @ObservationIgnored var onPlaybackStop: (() -> Void)?

    let engine = AVAudioEngine()
    let player = AVAudioPlayerNode()
    @ObservationIgnored private let input = PhoneVoiceInput()
    @ObservationIgnored private var recognizer: SFSpeechRecognizer?
    @ObservationIgnored private var speechTask: SFSpeechRecognitionTask?
    @ObservationIgnored private var startTask: Task<Void, Never>?
    @ObservationIgnored private var pollTask: Task<Void, Never>?
    @ObservationIgnored private var guardTask: Task<Void, Never>?
    @ObservationIgnored private var recognitionID = UUID()
    @ObservationIgnored private var captureID = UUID()
    @ObservationIgnored private var turn = PhoneVoiceTurn()
    @ObservationIgnored private var changedAt: ContinuousClock.Instant?
    @ObservationIgnored private var finishingAt: ContinuousClock.Instant?
    @ObservationIgnored private var captureBegan = ContinuousClock.now
    @ObservationIgnored private var observers: [NSObjectProtocol] = []
    @ObservationIgnored private var tapInstalled = false
    @ObservationIgnored private var waiting = false
    @ObservationIgnored private var playback = false
    @ObservationIgnored private var playbackText = ""
    @ObservationIgnored private var probing = false
    @ObservationIgnored private var paused = false
    @ObservationIgnored private var previousMode: Mode = .standby

    func dictate() {
        if mode == .dictation { finishDictation(); return }
        start(.dictation)
    }

    func finishDictation() {
        guard mode == .dictation else { return }
        if listening { finishInput() } else { stop() }
    }

    func toggleDialogue() {
        switch mode {
        // A deliberate tap is a manual wake. The standby control remains
        // available when the user wants to wait for the next “Hey Trusty”.
        case .off, .dictation: start(.awake)
        default: stop()
        }
    }

    func wake() {
        if mode == .awake && playback {
            stopPlayback()
            restartAfterTail()
        } else if mode == .standby && listening {
            mode = .awake
            // Discard standby chatter without closing the audio route.
            turn = PhoneVoiceTurn()
            startRecognitionReplacingTask()
        } else { start(.awake) }
    }

    func standby() { start(.standby) }

    func toggleMute() {
        if mode == .muted { start(previousMode); return }
        guard mode == .awake || mode == .standby else { return }
        let saved = mode
        stop()
        previousMode = saved
        mode = .muted
    }

    func setWaiting(_ value: Bool) {
        guard value != waiting else { return }
        waiting = value
        guard engine.isRunning, !playback, !requesting else { return }
        if value {
            stopRecognition()
        } else if guardTask == nil {
            listen()
        }
    }

    /// Call before rendering, and pass false only on stop or hardware playback drain.
    func setPlayback(active: Bool, text: String = "") {
        if active { playbackText = text }
        guard playback != active else { return }
        playback = active
        guardTask?.cancel()
        guardTask = nil
        guard engine.isRunning, mode == .awake || mode == .standby else { return }
        if active {
            stopRecognition()
            engine.inputNode.isVoiceProcessingInputMuted = true
            input.monitor(true)
            paused = false
            probing = false
        } else {
            paused = false
            probing = false
            restartAfterTail()
        }
    }

    private func stopPlayback() {
        let shouldStop = playback
        playback = false
        probing = false
        paused = false
        guardTask?.cancel()
        guardTask = nil
        if shouldStop { onPlaybackStop?() }
    }

    private func restartAfterTail() {
        stopRecognition()
        input.monitor(false)
        guardTask?.cancel()
        guardTask = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(320)) } catch { return }
            guard let self else { return }
            self.guardTask = nil
            if !self.playback {
                self.engine.inputNode.isVoiceProcessingInputMuted = false
                if !self.waiting { self.listen() }
            }
        }
    }

    private func start(_ target: Mode) {
        stop()
        issue = nil
        requesting = true
        mode = target
        let id = captureID
        startTask = Task { [weak self] in
            guard let self, captureID == id, !Task.isCancelled else { return }
            do {
                let allowed: Bool
                if AVAudioApplication.shared.recordPermission == .granted { allowed = true }
                else { allowed = await AVAudioApplication.requestRecordPermission() }
                guard captureID == id else { return }
                guard allowed else { throw ChatError("Allow microphone access in Settings to use voice.") }
                let status = SFSpeechRecognizer.authorizationStatus() == .authorized ? .authorized : await withCheckedContinuation { continuation in
                    SFSpeechRecognizer.requestAuthorization { @Sendable value in continuation.resume(returning: value) }
                }
                guard captureID == id else { return }
                guard status == .authorized else { throw ChatError("Allow speech recognition in Settings to use voice.") }
                #if targetEnvironment(simulator)
                // Simulator can advertise a healthy input and abort the process
                // when RemoteIO initializes. Report the limitation before touching it.
                fail("Use a physical device for live voice. Simulator microphone capture is unavailable.")
                return
                #else
                guard let speech = SFSpeechRecognizer(locale: Locale(identifier: "en-US")), speech.isAvailable else {
                    throw ChatError("Speech recognition is unavailable. Try again when it’s available.")
                }
                if target != .dictation && !speech.supportsOnDeviceRecognition {
                    throw ChatError("Hands-free voice requires on-device English speech recognition.")
                }
                recognizer = speech
                try await PhoneAudioRoute.shared.activate(for: id)
                guard captureID == id else { PhoneAudioRoute.shared.release(id); return }
                try await startEngine()
                requesting = false
                listening = true
                captureBegan = .now
                pollTask = Task { [weak self] in
                    while !Task.isCancelled {
                        do { try await Task.sleep(for: .milliseconds(65)) } catch { return }
                        self?.poll()
                    }
                }
                #endif
            } catch {
                if captureID == id { fail(error.localizedDescription) }
            }
        }
    }

    private func waitForAudioRoute(_ ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(2)
        while !ready() {
            try Task.checkCancellation()
            guard ContinuousClock.now < deadline else {
                throw ChatError("The microphone route didn’t become ready. Check the selected audio input and try again.")
            }
            try await Task.sleep(for: .milliseconds(50))
        }
        try Task.checkCancellation()
    }

    private func startEngine() async throws {
        let session = AVAudioSession.sharedInstance()
        try await waitForAudioRoute {
            session.isInputAvailable && !session.currentRoute.inputs.isEmpty &&
                session.inputNumberOfChannels > 0 && session.sampleRate > 0
        }
        let node = engine.inputNode
        if !node.isVoiceProcessingEnabled { try node.setVoiceProcessingEnabled(true) }
        guard node.isVoiceProcessingEnabled else { throw ChatError("Voice processing is unavailable on this audio route.") }
        if !engine.attachedNodes.contains(player) {
            engine.attach(player)
            engine.connect(player, to: engine.mainMixerNode, format: AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1))
        }
        // Voice processing may reconfigure the hardware after the session is active.
        // Check its hardware bus and let the tap negotiate the current output format.
        try await waitForAudioRoute {
            let hardware = node.inputFormat(forBus: 0)
            return hardware.sampleRate > 0 && hardware.channelCount > 0
        }
        let id = captureID
        node.isVoiceProcessingInputMuted = false
        _ = node.setMutedSpeechActivityEventListener { @Sendable [weak self] event in
            guard event == .started else { return }
            Task { @MainActor in
                guard let self, self.captureID == id, self.playback,
                      !self.paused, self.mode == .awake else { return }
                self.pauseForInterruption()
            }
        }
        let route = input
        node.installTap(onBus: 0, bufferSize: 960, format: nil) { @Sendable buffer, _ in route.receive(buffer) }
        tapInstalled = true
        // Attach recognition before the first hardware buffer arrives.
        startRecognition()
        engine.prepare()
        try engine.start()
        let center = NotificationCenter.default
        observers.append(center.addObserver(forName: AVAudioSession.interruptionNotification, object: session, queue: nil) { @Sendable [weak self] note in
            guard let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt, raw == AVAudioSession.InterruptionType.began.rawValue else { return }
            Task { @MainActor in if self?.captureID == id { self?.fail("Voice paused for an audio interruption.") } }
        })
        observers.append(center.addObserver(forName: AVAudioSession.routeChangeNotification, object: session, queue: nil) { @Sendable [weak self] note in
            guard let raw = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt, raw == AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue else { return }
            Task { @MainActor in if self?.captureID == id { self?.fail("Audio device disconnected. Tap voice to resume.") } }
        })
    }

    private func listen() {
        guard engine.isRunning, !waiting || probing, !playback || probing,
              mode == .awake || mode == .standby || mode == .dictation else { return }
        startRecognition()
        listening = true
        captureBegan = .now
    }

    private func startRecognitionReplacingTask() {
        let previous = speechTask
        startRecognition()
        previous?.cancel()
    }

    private func startRecognition() {
        guard let recognizer else { return }
        let id = UUID()
        recognitionID = id
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = mode != .dictation || recognizer.supportsOnDeviceRecognition
        request.contextualStrings = ["Hey Trusty", "Hey Trustee"]
        request.taskHint = mode == .standby ? .search : .dictation
        input.activate(request)
        speechTask = recognizer.recognitionTask(with: request) { @Sendable [weak self] result, error in
            let hypotheses = result?.transcriptions.prefix(5).map(\.formattedString) ?? []
            let final = result?.isFinal == true
            let problem = error as NSError?
            let noSpeech = problem?.domain == "kAFAssistantErrorDomain" && problem?.code == 1110
            let message = noSpeech ? nil : problem?.localizedDescription
            Task { @MainActor in
                guard let self else { return }
                let preferred = hypotheses.first
                let text = (self.mode == .standby || self.turn.addressed) ? hypotheses.first(where: { candidate in
                    var trial = self.turn
                    return trial.observe(candidate, waiting: self.mode == .standby, final: final)
                }) ?? preferred : preferred
                self.received(id: id, text: text, final: final || noSpeech, problem: message)
            }
        }
    }

    private func received(id: UUID, text: String?, final: Bool, problem: String?) {
        guard id == recognitionID, listening || finishingAt != nil else { return }
        if let problem {
            if probing { resumePlayback(); return }
            if finishingAt != nil { finishTurn(); return }
            fail(problem)
            return
        }
        if let text, !text.isEmpty {
            if probing {
                guard !PhoneVoiceTurn.matchesPlayback(text, reference: playbackText) else { return }
                probing = false
                paused = false
                playback = false
                waiting = false
                guardTask?.cancel()
                guardTask = nil
                onPlaybackStop?()
            }
            let old = turn.words
            if turn.observe(text, waiting: mode == .standby, final: final), mode == .standby {
                mode = .awake
            }
            if turn.words != old { changedAt = .now }
        }
        if final {
            if finishingAt != nil { finishTurn(); return }
            if probing { resumePlayback(); return }
            speechTask = nil
            input.finish()
            startRecognition()
        }
    }

    private func poll() {
        if playback && !probing && mode == .awake {
            if paused && input.confirmed { confirmInterruption() }
        }
        guard listening || finishingAt != nil else { return }
        let now = ContinuousClock.now
        let reading = input.reading
        level = reading.level < 0.02 ? 0 : reading.level
        detectsVoice = reading.voiced.map { $0.duration(to: now) < .milliseconds(230) } ?? false
        if let finishingAt {
            if finishingAt.duration(to: now) >= .milliseconds(350) { finishTurn() }
        } else if mode == .dictation && turn.words.isEmpty && captureBegan.duration(to: now) > .seconds(18) {
            fail("No clear speech was recognized. Tap the microphone to try again.")
        } else if !turn.words.isEmpty, let changedAt {
            let last = max(changedAt, reading.voiced ?? changedAt)
            if mode == .awake && last.duration(to: now) > .milliseconds(350)
                && (preparedAt.map { $0.duration(to: now) > .seconds(25) } ?? true) {
                preparedAt = now
                onSpeechEnding?()
            }
            if last.duration(to: now) > .milliseconds(1350) { finishInput() }
        }
    }

    private func finishInput() {
        guard finishingAt == nil else { return }
        finishingAt = .now
        input.finish()
    }

    private func finishTurn() {
        let words = turn.words
        lastUtteranceEnd = input.reading.voiced
        let continuous = mode == .awake || mode == .standby
        stopRecognition()
        if continuous {
            if !words.isEmpty {
                waiting = true
                onUtterance?(words)
            } else { listen() }
        } else {
            stop()
            if !words.isEmpty { onUtterance?(words) }
        }
    }

    /// The voice processor monitors speech activity while its microphone output is muted.
    /// While output is audible the recognizer gets zero microphone samples.
    private func pauseForInterruption() {
        paused = true
        onPlaybackPause?(true)
        let session = AVAudioSession.sharedInstance()
        let tail = max(0.32, session.outputLatency + session.ioBufferDuration * 2 + 0.18)
        input.didPause(tail: tail)
        engine.inputNode.isVoiceProcessingInputMuted = false
        guardTask?.cancel()
        guardTask = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(tail + 0.40)) } catch { return }
            self?.resumePlayback()
        }
    }

    private func confirmInterruption() {
        guardTask?.cancel()
        probing = true
        listen()
        guardTask = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(2)) } catch { return }
            self?.resumePlayback()
        }
    }

    private func resumePlayback() {
        guard playback else { return }
        guardTask?.cancel()
        guardTask = nil
        probing = false
        paused = false
        stopRecognition()
        engine.inputNode.isVoiceProcessingInputMuted = true
        input.monitor(true)
        onPlaybackPause?(false)
    }

    private func stopRecognition() {
        recognitionID = UUID()
        input.finish()
        speechTask?.cancel()
        speechTask = nil
        turn = PhoneVoiceTurn()
        changedAt = nil
        preparedAt = nil
        finishingAt = nil
        listening = false
        level = 0
        detectsVoice = false
    }

    private func fail(_ message: String) {
        stop()
        issue = message
    }

    func stop() {
        let oldID = captureID
        captureID = UUID()
        startTask?.cancel()
        startTask = nil
        pollTask?.cancel()
        pollTask = nil
        stopPlayback()
        stopRecognition()
        if tapInstalled {
            _ = engine.inputNode.setMutedSpeechActivityEventListener(nil)
            engine.inputNode.isVoiceProcessingInputMuted = false
            engine.inputNode.removeTap(onBus: 0)
            input.monitor(false)
            tapInstalled = false
        }
        if engine.isRunning { engine.stop() }
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        PhoneAudioRoute.shared.release(oldID)
        recognizer = nil
        requesting = false
        waiting = false
        mode = .off
    }
}
