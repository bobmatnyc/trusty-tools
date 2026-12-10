import Accelerate
import AVFAudio
import Foundation
import Observation
import os
import Speech
import UIKit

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
    private let acknowledgment = AVAudioPlayerNode()
    private var clipIndex = 0
    private var acknowledgmentEcho: String?
    private var wordsBeforeClip = ""
    private var echoDeadline = ContinuousClock.now
    private let clips: [(String, AVAudioPCMBuffer)] = [
        ("voice-listening", "I'm listening"), ("voice-go-ahead", "Go ahead")
    ].compactMap { asset, phrase in
        guard let data = NSDataAsset(name: asset)?.data, !data.isEmpty,
              let format = AVAudioFormat(standardFormatWithSampleRate: 24000, channels: 1),
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: UInt32(data.count / 2)),
              let samples = buffer.floatChannelData?[0] else { return nil }
        buffer.frameLength = buffer.frameCapacity
        data.withUnsafeBytes { bytes in
            for i in 0..<Int(buffer.frameLength) {
                samples[i] = Float(Int16(littleEndian: bytes.loadUnaligned(fromByteOffset: 2*i, as: Int16.self))) / 32768
            }
        }
        return (phrase, buffer)
    }

    private func acknowledgeInterruption(after words: String) {
        guard engine.isRunning, !clips.isEmpty else { return }
        let (phrase, clip) = clips[clipIndex % clips.count]
        clipIndex = (clipIndex + 1) % clips.count
        wordsBeforeClip = words
        acknowledgmentEcho = phrase
        echoDeadline = .now + .seconds(2)
        acknowledgment.volume = 0.45
        acknowledgment.scheduleBuffer(clip)
        acknowledgment.play()
    }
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
            input.monitor(true)
            paused = false
            probing = false
        } else {
            paused = false
            if probing {
                // The next words and the already captured interruption share one turn.
                probing = false
                waiting = false
            } else { restartAfterTail() }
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
            if !self.waiting && !self.playback { self.listen() }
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
                try startEngine()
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

    private func startEngine() throws {
        let session = AVAudioSession.sharedInstance()
        let node = engine.inputNode
        try node.setVoiceProcessingEnabled(true)
        guard node.isVoiceProcessingEnabled else { throw ChatError("Voice processing is unavailable on this audio route.") }
        let sampleFormat = node.outputFormat(forBus: 0)
        guard sampleFormat.sampleRate > 0, sampleFormat.channelCount > 0 else { throw ChatError("No microphone input is available.") }
        if !engine.attachedNodes.contains(player) {
            engine.attach(acknowledgment)
            engine.connect(acknowledgment, to: engine.mainMixerNode, format: AVAudioFormat(standardFormatWithSampleRate: 24000, channels: 1))
            engine.attach(player)
            engine.connect(player, to: engine.mainMixerNode, format: AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1))
        }
        let id = captureID
        let route = input
        node.installTap(onBus: 0, bufferSize: 960, format: sampleFormat) { @Sendable buffer, _ in route.receive(buffer) }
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
        acknowledgmentEcho = nil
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
            if finishingAt != nil { finishTurn(); return }
            fail(problem)
            return
        }
        var cleanText = text
        if let text, let phrase = acknowledgmentEcho {
            cleanText = PhoneVoiceTurn.removingClip(text, phrase: phrase, after: wordsBeforeClip)
        }
        if let text = cleanText, !text.isEmpty, !(ContinuousClock.now < echoDeadline && acknowledgmentEcho.map { PhoneVoiceTurn.matchesPlayback(text, reference: $0) } == true) {
            if probing {
                guard !PhoneVoiceTurn.matchesPlayback(text, reference: playbackText) else { return }
                probing = false
                paused = false
                playback = false
                waiting = false
                guardTask?.cancel()
                guardTask = nil
                onPlaybackStop?()
                acknowledgeInterruption(after: text)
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
        if playback && !probing && input.nearSpeech { mutedSpeech(began: true) }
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

    /// Monitor echo-cancelled microphone frames without muting the audio route.
    /// While output is audible the recognizer gets zero microphone samples.
    private func mutedSpeech(began: Bool) {
        guard playback, mode == .awake else { return }
        if began {
            guard !paused else { return }
            paused = true
            onPlaybackPause?(true)
            guardTask?.cancel()
            probing = true
            listen()
            guardTask = Task { [weak self] in
                guard let self else { return }
                do { try await Task.sleep(for: .seconds(2)) } catch { return }
                if self.probing { self.resumePlayback() }
            }
        } else if paused && !probing { resumePlayback() }
    }

    private func resumePlayback() {
        guard playback else { return }
        guardTask?.cancel()
        guardTask = nil
        probing = false
        paused = false
        stopRecognition()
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
            engine.inputNode.removeTap(onBus: 0)
            input.monitor(false)
            tapInstalled = false
        }
        if engine.isRunning { acknowledgment.stop(); engine.stop() }
        acknowledgmentEcho = nil
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        PhoneAudioRoute.shared.release(oldID)
        recognizer = nil
        requesting = false
        waiting = false
        mode = .off
    }
}
