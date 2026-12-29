import AVFAudio
import Foundation
import Observation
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
    /// Why the last spoken words wait in the message box (#13447).
    private(set) var note: String?
    private(set) var requesting = false
    /// The microphone records. `requesting` lasts longer, until the first sound arrives (#14218).
    private(set) var capturing = false
    private(set) var lastUtteranceEnd: ContinuousClock.Instant?
    /// #13703: live dictated words for the composer; empty outside dictation.
    private(set) var partial = ""
    /// A finished turn of the voice conversation; the only words that may send by themselves.
    @ObservationIgnored var onUtterance: ((String) -> Void)?
    /// #13703: words that wait for Send: every dictation, and a conversation turn cut short.
    @ObservationIgnored var onKeep: ((String) -> Void)?
    @ObservationIgnored var onSpeechEnding: (() -> Void)?
    @ObservationIgnored private var preparedAt: ContinuousClock.Instant?
    @ObservationIgnored var onPlaybackPause: ((Bool) -> Void)?
    @ObservationIgnored var onPlaybackStop: (() -> Void)?

    let engine = AVAudioEngine()
    let player = AVAudioPlayerNode()
    @ObservationIgnored private let input = PhoneVoiceInput()
    @ObservationIgnored private let microphone: any PhoneMicrophone
    /// Makes each recognition request; tests note what is appended to it.
    @ObservationIgnored private let makeRequest: () -> SFSpeechAudioBufferRecognitionRequest
    @ObservationIgnored private var limitTask: Task<Void, Never>?
    /// When the last reply ended, until the first turn after it.
    @ObservationIgnored private var replyEnded: ContinuousClock.Instant? { didSet { echoOver = false } }
    @ObservationIgnored private var echoOver = false
    @ObservationIgnored private var firstText: ContinuousClock.Instant?
    @ObservationIgnored private var inputClosed = false
    @ObservationIgnored private var recognizer: SFSpeechRecognizer?
    @ObservationIgnored private var speechTask: SFSpeechRecognitionTask?
    @ObservationIgnored private var startTask: Task<Void, Never>?
    @ObservationIgnored private var pollTask: Task<Void, Never>?
    @ObservationIgnored private var guardTask: Task<Void, Never>?
    @ObservationIgnored private var recognitionID = UUID()
    @ObservationIgnored private var captureID = UUID()
    @ObservationIgnored private var turn = PhoneVoiceTurn()
    @ObservationIgnored private var changedAt: ContinuousClock.Instant?
    @ObservationIgnored private var heardAt: ContinuousClock.Instant?
    @ObservationIgnored private var finishingAt: ContinuousClock.Instant?
    @ObservationIgnored private var requestBegan = ContinuousClock.now
    @ObservationIgnored private var observers: [NSObjectProtocol] = []
    @ObservationIgnored private var waiting = false
    @ObservationIgnored private var playback = false
    @ObservationIgnored private var playbackText = ""
    @ObservationIgnored private var probing = false
    @ObservationIgnored private var paused = false
    @ObservationIgnored private var previousMode: Mode = .standby

    init(microphone: (any PhoneMicrophone)? = nil,
         makeRequest: @escaping () -> SFSpeechAudioBufferRecognitionRequest = { SFSpeechAudioBufferRecognitionRequest() }) {
        self.microphone = microphone ?? PhoneEngineMicrophone(engine: engine, player: player)
        self.makeRequest = makeRequest
    }

    /// When the composer opens: nothing here records, activates audio or asks for permission.
    func prepare() { microphone.prepare() }

    var sign: PhoneDictationLive.Sign {
        PhoneDictationLive.sign(mode: mode, requesting: requesting, listening: listening)
    }

    func dictate() {
        if mode == .dictation { finishDictation(); return }
        start(.dictation)
    }

    func finishDictation() {
        guard mode == .dictation else { return }
        if listening || finishingAt != nil { finishInput() } else { stop() }
    }

    /// How long a finished input waits for its last result. Dictation ends in the middle of speech, so it gets
    /// longer. A conversation turn ends after 1.35 s of silence: by then its words are here, and the reply waits.
    private var lastWordsLimit: Duration { mode == .dictation ? .milliseconds(1200) : .milliseconds(350) }
    /// The last words are still on their way through the audio buffers when the user taps.
    private static let closingDelay = Duration.milliseconds(120)

    /// Ends dictation and returns once its last words are kept (#14218). `poll` ends it after `lastWordsLimit`
    /// at the latest; the limit here holds when no poll runs.
    func endDictation() async {
        finishDictation()
        let limit = ContinuousClock.now + .milliseconds(1500)
        while mode == .dictation, ContinuousClock.now < limit {
            do { try await Task.sleep(for: .milliseconds(20)) } catch { break }
        }
        if mode == .dictation { stop() }
    }

    /// Ends whatever listens and returns once its last words are kept, not sent (#14218).
    func endListening() async {
        // From here on the turn of a conversation ends as a dictation does: with `onKeep`.
        if mode == .awake, !playback, listening || finishingAt != nil { mode = .dictation }
        if mode == .dictation { await endDictation() }
        if mode != .off { stop() }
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
            resumeAfterReply()
        } else if mode == .standby && listening {
            mode = .awake
            // Discard standby chatter without closing the audio route.
            turn = PhoneVoiceTurn()
            startRecognitionReplacingTask()
        } else { start(.awake) }
    }

    /// The box is empty again, so the note about it has done its work.
    func clearNote() { note = nil }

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
        guard microphone.isRunning, !playback, !requesting else { return }
        if value {
            keepWords()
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
        guard microphone.isRunning, mode == .awake || mode == .standby else { return }
        if active {
            stopRecognition()
            microphone.mute(true)
            input.monitor(true)
            replyEnded = nil
            paused = false
            probing = false
        } else {
            paused = false
            probing = false
            resumeAfterReply()
        }
    }

    private func stopPlayback() {
        let shouldStop = playback
        if shouldStop { replyEnded = .now } // Also for a start that follows at once.
        playback = false
        probing = false
        paused = false
        guardTask?.cancel()
        guardTask = nil
        if shouldStop { onPlaybackStop?() }
    }

    /// Listens again at the end of a reply. The microphone is open at once (#13447): it used to stay shut for
    /// 320 ms, against the last sound of the reply in the room. Now a turn that may be that sound waits for a tap on Send
    /// (`PhoneReplyEcho`).
    private func resumeAfterReply() {
        stopRecognition()
        input.monitor(false)
        guardTask?.cancel()
        guardTask = nil
        microphone.mute(false)
        replyEnded = .now
        if !waiting { listen() }
    }

    /// The longest wait for an answer to the permission questions, and for the audio start after them.
    @ObservationIgnored var startLimits = (permission: Duration.seconds(60), audio: Duration.seconds(8)) // Tests shorten it.

    /// #14218: `listening`, the one sign of listening, comes only after the first buffer has arrived.
    /// Every other way out of a start ends in `issue`.
    private func start(_ target: Mode) {
        stop()
        issue = nil
        requesting = true
        mode = target
        let id = captureID, tapped = ContinuousClock.now
        limitStart(startLimits.permission, "Voice needs your permission. Tap the microphone and answer the question.")
        startTask = Task { [weak self] in
            guard let self, captureID == id, !Task.isCancelled else { return }
            do {
                try await microphone.authorize()
                guard captureID == id else { return }
                limitStart(startLimits.audio, "The microphone didn’t start. Try again.")
                recognizer = try microphone.recognizer(dictation: target == .dictation)
                input.open()
                try await microphone.open(id, input: input, ready: { self.capturing = true; self.startRecognition() }) { [weak self] event in
                    guard let self, captureID == id else { return }
                    switch event {
                    case .speech: if playback, !paused, mode == .awake { pauseForInterruption() }
                    case .failed(let message): fail(message)
                    }
                }
                try await firstSound()
                guard captureID == id else { return }
                limitTask?.cancel()
                requesting = false
                listening = true
                VoiceTiming.mark("tap", turn: nil, at: tapped)
                VoiceTiming.mark("listening", turn: nil)
                // Not in a conversation: the microphone could hear the word, and the turn would send itself.
                if target == .dictation, UIAccessibility.isVoiceOverRunning { UIAccessibility.post(notification: .announcement, argument: "Listening") }
                pollTask = Task { [weak self] in
                    while !Task.isCancelled {
                        do { try await Task.sleep(for: .milliseconds(65)) } catch { return }
                        guard let self else { return }
                        if microphone.isRunning { poll() } else { fail("The microphone stopped. Tap it to go on.") }
                    }
                }
            } catch {
                if captureID == id { fail(error.localizedDescription) }
            }
        }
    }

    private func limitStart(_ limit: Duration, _ message: String) {
        let id = captureID
        limitTask?.cancel()
        limitTask = Task { [weak self] in
            do { try await Task.sleep(for: limit) } catch { return }
            if let self, captureID == id, requesting { fail(message) }
        }
    }

    /// Waits for sound. Digital silence alone counts after 600 ms: a Bluetooth input sends it while it opens.
    private func firstSound() async throws {
        let began = ContinuousClock.now
        while true {
            try Task.checkCancellation()
            let waited = began.duration(to: .now)
            switch input.arrival {
            case .signal: return
            case .silence: if waited >= .milliseconds(600) { return }
            case .nothing: break
            }
            guard waited < .seconds(3) else {
                throw ChatError("No sound arrives from the microphone. Check the selected audio input and try again.")
            }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    private func listen() {
        guard microphone.isRunning, !waiting || probing, !playback || probing,
              mode == .awake || mode == .standby || mode == .dictation else { return }
        startRecognition()
        listening = true
    }

    private func startRecognitionReplacingTask(last: Double? = nil) {
        let previous = speechTask
        startRecognition(last: last)
        previous?.cancel()
    }

    private func startRecognition(last: Double? = nil) {
        requestBegan = .now
        let id = UUID()
        recognitionID = id
        let request = makeRequest()
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = mode != .dictation || recognizer?.supportsOnDeviceRecognition == true
        request.contextualStrings = ["Hey Trusty", "Hey Trustee"]
        request.taskHint = mode == .standby ? .search : .dictation
        input.activate(request, id: id, last: last)
        let input = input
        speechTask = recognizer?.recognitionTask(with: request) { @Sendable [weak self] result, error in
            let hypotheses = result?.transcriptions.prefix(5).map { PhoneHeard($0) } ?? []
            let final = result?.isFinal == true
            let problem = error as NSError?
            let noSpeech = problem?.domain == "kAFAssistantErrorDomain" && problem?.code == 1110
            let message = noSpeech ? nil : problem?.localizedDescription
            input.reported(id, text: hypotheses.contains { !$0.text.isEmpty }, ended: final || problem != nil)
            Task { @MainActor in
                guard let self else { return }
                let preferred = hypotheses.first
                let heard = (self.mode == .standby || self.turn.addressed) ? hypotheses.first(where: { candidate in
                    var trial = self.turn
                    return trial.observe(candidate.text, waiting: self.mode == .standby, final: final, span: candidate.span)
                }) ?? preferred : preferred
                self.received(id: id, text: heard?.text, span: heard?.span, final: final || noSpeech, problem: message)
            }
        }
    }

    private func received(id: UUID, text: String?, span: ClosedRange<Double>? = nil, final: Bool, problem: String?) {
        guard id == recognitionID, listening || requesting || finishingAt != nil else { return }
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
            if firstText == nil { firstText = .now }
            let old = turn.words
            // #14218: only a pause lets a result start again instead of replacing the text.
            let paused = heardAt.map { $0.duration(to: .now) >= PhoneVoiceTurn.pause } ?? false
            heardAt = .now
            if turn.observe(text, waiting: mode == .standby, final: final, span: span, paused: paused,
                            reported: requestBegan.duration(to: .now) / .seconds(1)), mode == .standby {
                mode = .awake
            }
            if turn.words != old { changedAt = .now }
            partial = PhoneDictationLive.partial(mode: mode, words: turn.words)
        }
        if final {
            turn.closeRequest() // #14218: a last result without text keeps the words before it.
            if finishingAt != nil {
                // The request ended by itself at the tap: a new one hears the last sound that is on its way.
                if mode == .dictation, !inputClosed, microphone.isRunning { startRecognition() } else { finishTurn() }
                return
            }
            if probing { resumePlayback(); return }
            speechTask = nil
            startRecognition() // `input` kept what came since the request ended.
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
        if finishingAt == nil, let replyEnded, !echoOver, replyEnded.duration(to: now) >= PhoneReplyEcho.settled,
           firstText == nil, reading.loud == nil {
            echoOver = true
            startRecognitionReplacingTask(last: 0.6) // All after the reply's tail: a soft word may be in there.
        }
        if let finishingAt {
            let waited = finishingAt.duration(to: now)
            if !inputClosed, waited >= Self.closingDelay { closeInput() }
            if waited >= lastWordsLimit { finishTurn() }
        } else if mode == .dictation {
            // #14218: silence never ends dictation. Apple plans for one minute per request, so a new one
            // takes over before that, in a pause when there is one.
            let age = requestBegan.duration(to: now)
            let quiet = reading.voiced.map { $0.duration(to: now) > .milliseconds(700) } ?? true
            if age > .seconds(58) || (age > .seconds(50) && quiet) {
                turn.closeRequest()
                startRecognitionReplacingTask()
            }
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
        listening = false
        if mode != .dictation { closeInput() } // Its last 1.35 s are silent.
    }

    private func closeInput() {
        inputClosed = true
        input.finish()
    }

    private func finishTurn() {
        let words = turn.words
        lastUtteranceEnd = input.reading.voiced
        guard mode == .awake || mode == .standby else { stop(); return }
        let reading = input.reading, session = AVAudioSession.sharedInstance()
        let echo = PhoneReplyEcho.possible(ended: replyEnded, sounded: reading.sounded, loud: reading.loud, text: firstText,
                                           latency: session.inputLatency + session.ioBufferDuration)
            || (replyEnded != nil && PhoneReplyEcho.approves(words, after: playbackText))
        stopRecognition()
        guard !words.isEmpty else { listen(); return }
        replyEnded = nil
        if echo {
            note = PhoneReplyEcho.note
            onKeep?(words)
            listen()
        } else {
            waiting = true
            onUtterance?(words)
        }
    }

    private func keepWords() {
        let words = turn.words
        turn = PhoneVoiceTurn()
        partial = ""
        if !words.isEmpty { onKeep?(words) }
    }

    /// The voice processor monitors speech activity while its microphone output is muted.
    /// While output is audible the recognizer gets zero microphone samples.
    private func pauseForInterruption() {
        paused = true
        onPlaybackPause?(true)
        let session = AVAudioSession.sharedInstance()
        let tail = max(0.32, session.outputLatency + session.ioBufferDuration * 2 + 0.18)
        input.didPause(tail: tail)
        microphone.mute(false)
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
        microphone.mute(true)
        input.monitor(true)
        onPlaybackPause?(false)
    }

    private func stopRecognition() {
        recognitionID = UUID()
        input.finish()
        speechTask?.cancel()
        speechTask = nil
        turn = PhoneVoiceTurn()
        partial = ""
        changedAt = nil
        preparedAt = nil
        finishingAt = nil
        inputClosed = false
        firstText = nil
        listening = false
        level = 0
        detectsVoice = false
    }

    private func fail(_ message: String) {
        stop()
        issue = message
    }

    func stop() {
        keepWords()
        let oldID = captureID
        captureID = UUID()
        limitTask?.cancel()
        limitTask = nil
        startTask?.cancel()
        startTask = nil
        pollTask?.cancel()
        pollTask = nil
        stopPlayback()
        stopRecognition()
        input.monitor(false)
        microphone.close(oldID)
        recognizer = nil
        requesting = false
        capturing = false
        waiting = false
        mode = .off
    }
}

private extension PhoneHeard {
    /// Partial results often carry no times; then every segment reads zero.
    init(_ result: SFTranscription) {
        text = result.formattedString
        if let first = result.segments.first, let last = result.segments.last {
            let end = last.timestamp + last.duration
            if end > 0, end >= first.timestamp { span = first.timestamp...end }
        }
    }
}

#if DEBUG
/// Test seam (#13703): drives the real recognition and turn-finish path without audio hardware.
extension PhoneVoice {
    func simulateRecognition(_ hypotheses: [String], mode target: Mode) {
        simulateResults(hypotheses.map { PhoneHeard(text: $0) }, mode: target)
    }

    func simulateResults(_ results: [PhoneHeard], mode target: Mode) {
        mode = target
        listening = true
        for heard in results {
            received(id: recognitionID, text: heard.text, span: heard.span, final: false, problem: nil)
        }
    }

    /// Lets `seconds` pass without speech, then runs one poll.
    func simulateSilence(seconds: Double) {
        changedAt = changedAt?.advanced(by: .seconds(-seconds))
        heardAt = heardAt?.advanced(by: .seconds(-seconds))
        requestBegan = requestBegan.advanced(by: .seconds(-seconds))
        finishingAt = finishingAt?.advanced(by: .seconds(-seconds))
        poll()
    }

    var requestAge: Duration { requestBegan.duration(to: .now) }

    func simulateTurnEnd() { finishTurn() }

    /// True after dictation was ended and before its last result arrived.
    var awaitsLastResult: Bool { finishingAt != nil }

    /// Nil text is the "no speech" error or a final result without words.
    func simulateLastResult(_ text: String?, span: ClosedRange<Double>? = nil) {
        received(id: recognitionID, text: text, span: span, final: true, problem: nil)
    }

    func simulateFailure() { fail("Voice paused for an audio interruption.") }
}
#endif
