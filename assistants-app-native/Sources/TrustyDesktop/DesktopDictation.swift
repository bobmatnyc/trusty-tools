import SwiftUI
import AppKit
import AVFoundation
import Speech
import Accelerate
import os

@MainActor @Observable
class DesktopDictation {
    private(set) var capturing = false
    private(set) var active = false
    /// #14218: switched on, and no sound has arrived yet.
    var starting: Bool { active && !capturing && !finishing }
    private(set) var issue: String?
    private(set) var inputHint: String?
    @ObservationIgnored private var hintTask: Task<Void, Never>?
    @ObservationIgnored weak var editor: DraftTextView?
    @ObservationIgnored private var inputLevel = OSAllocatedUnfairLock(initialState: MicrophoneSample())

    @ObservationIgnored private let envelope = OSAllocatedUnfairLock(initialState: WaveformHistory())
    var waveform: WaveformHistory { envelope.withLock { $0 } }

    @ObservationIgnored private var deviceVoice: DeviceVoiceActivity?
    var detectedVoice: ContinuousClock.Instant? { deviceVoice?.lastVoice }
    var hasVoiceDetector: Bool { deviceVoice != nil }

    var sample: MicrophoneSample { inputLevel.withLock { $0 } }
    @ObservationIgnored private(set) var hypothesisEnd: ContinuousClock.Instant?
    @ObservationIgnored private(set) var alternatives: [String] = []
    var recentVoice: ContinuousClock.Instant? { sample.voiced }

    func finishDialogueAudio() {
        releaseMicrophone()
        request?.endAudio()
    }

    @ObservationIgnored private var inputOpen = false
    @ObservationIgnored var dialogueGraph: DialogueAudioGraph?
    @ObservationIgnored private var captureGraph: DialogueAudioGraph?
    @ObservationIgnored private var directInput: DirectMicrophoneCapture?
    @ObservationIgnored private var inputOnly: InputOnlyCapture?
    @ObservationIgnored private var engine: AVAudioEngine?
    @ObservationIgnored private var recognizer: SFSpeechRecognizer?
    @ObservationIgnored private var recognition: SFSpeechRecognitionTask?
    @ObservationIgnored private var request: SFSpeechAudioBufferRecognitionRequest?
    @ObservationIgnored private var generation = UUID()
    static let endOfTurn: Duration = .milliseconds(1350)
    @ObservationIgnored private var manualSegments: [String] = []
    @ObservationIgnored private var manualPartial = ""
    @ObservationIgnored private var manualTimeout: Task<Void, Never>?
    /// #13703: receives the words however dictation ends; the composer puts them in the message box.
    @ObservationIgnored private var onWords: ((String) -> Void)?
    @ObservationIgnored private var finishing = false
    /// Runs once, after the last words are delivered.
    @ObservationIgnored private var onFinished: (() -> Void)?

    // #14631: dictation with a speech model. The hands-free conversation never uses it.
    @ObservationIgnored let model: (any SpeechModel)?
    @ObservationIgnored var limits = DictationLimits()
    /// Hears a recording again when the model has failed.
    @ObservationIgnored var appleWords: RecordedWords.Recognition = { try await AppleRecording.words(in: $0) }
    private var chosen: DictationEngine?
    /// The engine of this dictation, or of the next one.
    var speechEngine: DictationEngine { chosen ?? DictationEngine.choose(for: model) }
    /// The microphone is off and the model still makes the text.
    private(set) var recognizing = false
    /// Not nil in a dictation with the model.
    @ObservationIgnored private var collector: SampleCollector?
    @ObservationIgnored private var recorded: RecordedWords?
    @ObservationIgnored private var earlierWords: Task<Void, Never>?
    @ObservationIgnored private var watch: Task<Void, Never>?
    @ObservationIgnored private var recordingNote: String?
    private static let log = Logger(subsystem: LocalIdentifiers.service("voice"), category: "dictation")

    init(model: (any SpeechModel)? = SpeechModels.builtIn) { self.model = model }

    /// Loads a model that is on this Mac. Never downloads one.
    func prepareModel() {
        if let model, model.state == .released { model.prepare() }
    }

    func toggle(keep: @escaping (String) -> Void) {
        if active, !recognizing {
            finishManualInput()
            return
        }
        editor?.window?.makeFirstResponder(editor)
        beginMessage(keep: keep)
        let id = generation
        Task {
            let speech = await Self.authorizeSpeech()
            guard generation == id else { return }
            // The model needs no such permission; Apple does, when it must stand in.
            guard speech == .authorized || collector != nil else {
                fail("Allow Speech Recognition for Trusty Assistants in System Settings to dictate.")
                return
            }
            let microphone = await AVCaptureDevice.requestAccess(for: .audio)
            guard generation == id else { return }
            guard microphone else {
                fail("Allow microphone access for Trusty Assistants in System Settings to dictate.")
                return
            }
            do { try await startAudio() }
            catch is CancellationError {}
            catch { fail(error.localizedDescription) }
        }
    }

    func beginMessage(keep: @escaping (String) -> Void) {
        let earlier = recorded?.task ?? earlierWords
        recorded = nil // An older recording goes on by itself, and its words come first.
        cancel()
        earlierWords = earlier
        prepareModel()
        let choice = DictationEngine.choose(for: model)
        chosen = choice
        if choice.usesModel { collector = SampleCollector(limit: limits.recording) }
        Self.log.info("\(choice.logLine, privacy: .public)")
        onWords = { [weak self] words in
            self?.editor?.commitMarkedText()
            keep(words)
        }
        active = true
        issue = nil
    }

    func receiveManual(_ text: String?, final: Bool) {
        guard active else { return }
        if let text, !text.isEmpty {
            manualPartial = text
            inputHint = nil
            hintTask?.cancel()
        }
        if final, !manualPartial.isEmpty {
            manualSegments.append(manualPartial)
            manualPartial = ""
        }
        if finishing {
            if final { finishNow() }
            return
        }
        guard !manualPartial.isEmpty || !manualSegments.isEmpty else { return }
        manualTimeout?.cancel()
        manualTimeout = Task {
            do { try await Task.sleep(for: Self.endOfTurn) } catch { return }
            while let last = recentVoice {
                let remaining = ContinuousClock.now.duration(to: last + Self.endOfTurn)
                if remaining <= .zero { break }
                do { try await Task.sleep(for: remaining) } catch { return }
            }
            finishManualInput()
        }
    }

    func finishManualInput() {
        guard active, !finishing else { return }
        finishing = true
        manualTimeout?.cancel()
        if let collector, let model { return recognize(collector, with: model) }
        finishDialogueAudio()
        manualTimeout = Task {
            // #14218: a late last result still counts; it ends the wait as soon as it comes.
            do { try await Task.sleep(for: .milliseconds(1200)) } catch { return }
            finishNow()
        }
    }

    /// Ends dictation as `finishManualInput` does, then runs `done`; at once when dictation is off (#13703).
    /// A repeated call during the wait adds nothing.
    func finish(then done: @escaping () -> Void) {
        guard active else { done(); return }
        onFinished = done
        finishManualInput()
        recorded?.send(within: limits.sending, done) { [weak self] in self?.issue = DictationLimits.sendingNote }
    }

    /// Turns the recording into text; the 1.2 s for Apple's last result do not apply (#14631).
    private func recognize(_ collector: SampleCollector, with model: any SpeechModel) {
        let heard = recentVoice != nil
        releaseMicrophone()
        generation = UUID() // Ends a start that still waits for the microphone.
        watch?.cancel()
        let (samples, complete) = collector.take()
        guard !samples.isEmpty || earlierWords != nil, let deliver = onWords else {
            let done = onFinished
            cancel()
            done?()
            return
        }
        let notes = [recordingNote, complete ? nil : "A part of the recording could not be read. Please check the text."]
        let words = RecordedWords(deliver: deliver)
        recorded = words
        recognizing = true
        words.start(samples, heard: heard, model: model, apple: appleWords, limits: limits, after: earlierWords) { [weak self, weak words] note in
            guard let self else { return }
            let shown = (notes + [note]).compactMap { $0 }.joined(separator: " ")
            if recorded === words {
                recorded = nil // `cancel` drops a recording with its waiting message; this one still has to send it.
                cancel()
                issue = shown.isEmpty ? nil : shown
            } else if !shown.isEmpty { issue = shown }
        }
    }

    /// The level ends a recording after a pause, as partial words do for Apple; so does its longest length.
    private func watchRecording(_ collector: SampleCollector) {
        watch?.cancel()
        watch = Task { [weak self] in
            var silence = SilenceStop()
            while true {
                do { try await Task.sleep(for: .milliseconds(50)) } catch { return }
                guard let self else { return }
                if recentVoice != nil, inputHint != nil { inputHint = nil }
                if collector.isFull { recordingNote = limits.recordingNote }
                if collector.isFull || silence.ended(voice: recentVoice, now: .now) { return finishManualInput() }
            }
        }
    }

    /// Ends dictation at once with the words heard so far. Does nothing when dictation is off.
    /// With the model the words follow when they are ready, also after the view is gone.
    func finishNow() {
        guard active else { return }
        if collector != nil { return finishManualInput() }
        let text = (manualSegments + [manualPartial]).filter { !$0.isEmpty }.joined(separator: " ")
        let deliver = onWords, done = onFinished
        cancel()
        if !text.isEmpty { deliver?(text) }
        done?()
    }

    // These callbacks may run on Speech or realtime audio queues.
    private nonisolated static func authorizeSpeech() async -> SFSpeechRecognizerAuthorizationStatus {
        await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { continuation.resume(returning: $0) }
        }
    }

    private nonisolated static func tap(_ sink: @escaping @Sendable (AVAudioPCMBuffer) -> Void,
                                        monoFormat: AVAudioFormat, processedInput: Bool, echo: PlaybackEchoReference?, envelope: OSAllocatedUnfairLock<WaveformHistory>, activity: OSAllocatedUnfairLock<MicrophoneSample>) -> AVAudioNodeTapBlock {
        { buffer, time in
            guard buffer.frameLength > 0, let channels = buffer.floatChannelData else { return }
            var source = channels[0]
            if !processedInput && buffer.format.channelCount > 1 {
                // Raw interfaces can carry the mic on a channel other than the first.
                // VoiceProcessingIO also exports reference channels; never select those.
                var strongest: Float = -1
                for channel in 0..<Int(buffer.format.channelCount) {
                    let signal = buffer.format.isInterleaved ? channels[0] + channel : channels[channel]
                    var power: Float = 0
                    vDSP_svesq(signal, vDSP_Stride(buffer.stride), &power, vDSP_Length(buffer.frameLength))
                    if power > strongest { strongest = power; source = signal }
                }
            }
            // VoiceProcessingIO can expose extra channels on macOS. Transcribe the
            // same microphone samples that drive the input level and endpoint detector.
            let voice: AVAudioPCMBuffer
            let reference = echo?.recentSamples(at: time)
            if buffer.format.channelCount == 1 && reference == nil {
                voice = buffer
            } else {
                guard let mono = AVAudioPCMBuffer(pcmFormat: monoFormat, frameCapacity: buffer.frameLength),
                      let target = mono.floatChannelData?[0] else { return }
                mono.frameLength = buffer.frameLength
                if buffer.stride == 1 {
                    target.update(from: source, count: Int(buffer.frameLength))
                } else {
                    for i in 0..<Int(buffer.frameLength) { target[i] = source[i * buffer.stride] }
                }
                voice = mono
            }
            if let reference { PlaybackEchoReference.attenuate(voice, reference: reference) }
            guard let samples = voice.floatChannelData?[0] else { return }
            var rms: Float = 0
            vDSP_rmsqv(samples, 1, &rms, vDSP_Length(buffer.frameLength))
            let level = rms
            let now = ContinuousClock.now
            activity.withLock { $0.record(level, at: now) }
            envelope.withLockUnchecked {
                $0.record(samples, count: Int(voice.frameLength), sampleRate: voice.format.sampleRate, at: now)
            }
            sink(voice)
        }
    }

    private func startAudio() async throws {
        let recognizer = collector == nil ? SFSpeechRecognizer() : nil
        guard collector != nil || recognizer?.isAvailable == true else {
            throw ChatError("Speech recognition is unavailable for the current language.")
        }
        try await startCapture(recognizer, localOnly: false) { [weak self] text, _, final, problem in
            guard let self else { return }
            if let problem, !self.finishing { self.fail(problem); return }
            self.receiveManual(text, final: final || problem != nil)
        }
        if active, !requestHasWords, let deviceName = inputOnly?.deviceName ?? directInput?.deviceName {
            hintTask = Task {
                do { try await Task.sleep(for: .seconds(5)) } catch { return }
                guard active, capturing, !requestHasWords, collector == nil || recentVoice == nil else { return }
                inputHint = "Listening on \(deviceName)…"
            }
        }
    }

    @ObservationIgnored var waitingForWakeWord = false
    @ObservationIgnored var stagedInterruption: InterruptionInput?
    @ObservationIgnored private var interruptionInput: InterruptionInput?

    func listenForDialogue(_ update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) async throws {
        let staged = stagedInterruption
        stagedInterruption = nil
        cancel()
        let id = generation
        guard await Self.authorizeSpeech() == .authorized else {
            throw ChatError("Allow Speech Recognition for Trusty Assistants in System Settings.")
        }
        try Task.checkCancellation()
        guard generation == id else { throw CancellationError() }
        guard await AVCaptureDevice.requestAccess(for: .audio) else {
            throw ChatError("Allow microphone access for Trusty Assistants in System Settings.")
        }
        try Task.checkCancellation()
        guard generation == id else { throw CancellationError() }
        guard let recognizer = SFSpeechRecognizer(locale: Locale(identifier: "en-US")),
              recognizer.isAvailable, recognizer.supportsOnDeviceRecognition else {
            throw ChatError("Hands-free mode needs English (US) on-device speech recognition.")
        }
        if let staged, let format = staged.format {
            let tap = try recognitionInput(recognizer: recognizer, format: format, localOnly: true,
                                           processedInput: false, update: update)
            interruptionInput = staged
            staged.recognize(with: tap)
            capturing = true
        } else {
            try await startCapture(recognizer, localOnly: true, update: update)
        }
    }

    private func startCapture(_ recognizer: SFSpeechRecognizer?, localOnly: Bool,
                              update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) async throws {
        let graph = localOnly ? dialogueGraph : nil
        enum Route { case duplex, captureSession, direct }
        let routes: [Route]
        if !localOnly || waitingForWakeWord { routes = [.direct, .captureSession] }
        else if graph != nil && graph?.usesPlainMicrophone == false { routes = [.duplex, .captureSession, .direct] }
        else { routes = [.captureSession, .direct] }
        for (attempt, route) in routes.enumerated() {
            let id = generation
            do {
                switch route {
                case .duplex:
                    try capture(recognizer, localOnly: localOnly, graph: graph, update: update)
                case .captureSession:
                    let tap = try recognitionInput(recognizer: recognizer, format: InputOnlyCapture.format,
                                                   localOnly: localOnly, processedInput: false, update: update)
                    try startInputOnly(tap)
                case .direct:
                    directInput = try DirectMicrophoneCapture { format in
                        try recognitionInput(recognizer: recognizer, format: format, localOnly: localOnly,
                                             processedInput: false, update: update)
                    }
                }
                for _ in 0..<30 {
                    try Task.checkCancellation()
                    guard id == generation else { throw CancellationError() }
                    let current = sample
                    if current.captured != nil && ((localOnly && !waitingForWakeWord) || current.hasSignal || attempt + 1 == routes.count) {
                        capturing = true
                        return
                    }
                    try await Task.sleep(for: .milliseconds(50))
                }
                throw ChatError("No audio arrived from the current microphone. Check the input in Sound settings.")
            } catch is CancellationError { throw CancellationError() }
            catch {
                guard id == generation else { throw CancellationError() }
                releaseMicrophone()
                generation = UUID()
                recognition?.cancel()
                request = nil
                inputLevel.withLock { $0 = MicrophoneSample() }
                guard attempt + 1 < routes.count else { throw error }
                if let graph {
                    graph.usesPlainMicrophone = true
                }
                let retry = generation
                try await Task.sleep(for: .milliseconds(150))
                guard generation == retry else { throw CancellationError() }
            }
        }
    }

    func startInputOnly(_ tap: @escaping AVAudioNodeTapBlock) throws {
        let input = try InputOnlyCapture(tap: tap)
        inputOnly = input
        input.start()
    }

    private func capture(_ recognizer: SFSpeechRecognizer?, localOnly: Bool, graph: DialogueAudioGraph?,
                         update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) throws {
        let engine = try graph?.acquire(capture: true) ?? AVAudioEngine()
        var installed = false
        defer { if !installed { graph?.release(capture: true) } }
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { throw ChatError("No microphone input is available.") }
        let tap = try recognitionInput(recognizer: recognizer, format: format, localOnly: localOnly, processedInput: input.isVoiceProcessingEnabled, update: update)
        input.installTap(onBus: 0, bufferSize: 1024, format: format, block: tap)
        deviceVoice = DeviceVoiceActivity()
        self.engine = engine
        captureGraph = graph
        installed = true
        if !engine.isRunning {
            engine.prepare()
            try engine.start()
        }
    }

    /// Without a recognizer the samples go to the model's recording (#14631).
    func recognitionInput(recognizer: SFSpeechRecognizer?, format: AVAudioFormat, localOnly: Bool, processedInput: Bool = true,
                          update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) throws -> AVAudioNodeTapBlock {
        guard format.commonFormat == .pcmFormatFloat32,
              let mono = AVAudioFormat(standardFormatWithSampleRate: format.sampleRate, channels: 1) else {
            throw ChatError("The microphone input format is unavailable.")
        }
        inputLevel = OSAllocatedUnfairLock(initialState: MicrophoneSample())
        guard let recognizer else {
            guard let collector else { throw ChatError("Speech recognition is unavailable.") }
            requestHasWords = false
            watchRecording(collector)
            return Self.tap({ collector.add($0) }, monoFormat: mono, processedInput: processedInput, echo: nil, envelope: envelope, activity: inputLevel)
        }
        let request = makeRequest(for: recognizer, localOnly: localOnly)
        self.recognizer = recognizer
        inputOpen = true
        let route = OSAllocatedUnfairLock(uncheckedState: request)
        recognize(request, route: route, recognizer: recognizer, localOnly: localOnly, id: generation, update: update)
        return Self.tap({ voice in route.withLockUnchecked { $0.append(voice) } }, monoFormat: mono, processedInput: processedInput, echo: localOnly && processedInput ? dialogueGraph?.echo : nil, envelope: envelope, activity: inputLevel)
    }

    private func makeRequest(for recognizer: SFSpeechRecognizer, localOnly: Bool) -> SFSpeechAudioBufferRecognitionRequest {
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = localOnly || recognizer.supportsOnDeviceRecognition
        if localOnly { request.contextualStrings = ["Hey Trusty", "Hey Trustee"] }
        return request
    }

    @ObservationIgnored private var requestHasWords = false

    private func recognize(_ request: SFSpeechAudioBufferRecognitionRequest,
                           route: OSAllocatedUnfairLock<SFSpeechAudioBufferRecognitionRequest>,
                           recognizer: SFSpeechRecognizer, localOnly: Bool, id: UUID,
                           update: @escaping @MainActor (String?, String?, Bool, String?) -> Void) {
        self.request = request
        requestHasWords = false
        let began = ContinuousClock.now
        recognition = recognizer.recognitionTask(with: request) { @Sendable [weak self] result, error in
            let text = result?.bestTranscription.formattedString
            let last = result?.bestTranscription.segments.last
            let end = last.flatMap { $0.duration > 0 ? began + .seconds($0.timestamp + $0.duration) : nil }
            let alternatives = localOnly ? result?.transcriptions.dropFirst().prefix(2).map(\.formattedString) ?? [] : []
            var addressed: String?
            if localOnly, let best = result?.bestTranscription, let text {
                let segments = best.segments
                let offsets = zip(segments, segments.dropFirst()).compactMap { previous, next in
                    next.timestamp - previous.timestamp - previous.duration >= 0.4 ? next.substringRange.location : nil
                }
                addressed = WakeUtterance.addressedText(text, afterPausesAt: offsets)
            }
            let address = addressed
            let final = result?.isFinal == true
            let error = error as NSError?
            let noSpeech = error?.domain == "kAFAssistantErrorDomain" && error?.code == 1110
            let problem = noSpeech ? nil : error?.localizedDescription
            Task { @MainActor in
                guard let self, self.generation == id else { return }
                self.hypothesisEnd = end
                self.alternatives = alternatives
                if let text, !text.isEmpty { self.requestHasWords = true }
                update(text, address, final || noSpeech, problem)
                // Apple can end an empty request while the user is waiting to speak.
                guard final || noSpeech, problem == nil,
                      self.generation == id, self.inputOpen, let recognizer = self.recognizer else { return }
                let next = self.makeRequest(for: recognizer, localOnly: localOnly)
                route.withLockUnchecked { $0 = next }
                self.generation = UUID()
                self.recognize(next, route: route, recognizer: recognizer, localOnly: localOnly,
                               id: self.generation, update: update)
            }
        }
    }

    private func fail(_ message: String) {
        finishNow()
        cancel()
        issue = message
    }

    private func releaseMicrophone() {
        hintTask?.cancel()
        hintTask = nil
        inputHint = nil
        interruptionInput = nil
        stagedInterruption = nil
        directInput?.stop()
        directInput = nil
        inputOnly?.stop()
        inputOnly = nil
        deviceVoice = nil
        capturing = false
        inputOpen = false
        guard let engine else { return }
        engine.inputNode.removeTap(onBus: 0)
        if let captureGraph { captureGraph.release(capture: true) }
        else { engine.stop() }
        captureGraph = nil
        self.engine = nil
    }

    func cancel() {
        generation = UUID()
        hypothesisEnd = nil
        alternatives = []
        inputLevel.withLock { $0 = MicrophoneSample() }
        envelope.withLock { $0 = WaveformHistory() }
        releaseMicrophone()
        recognition?.cancel()
        recognition = nil
        recognizer = nil
        request = nil
        onWords = nil
        onFinished = nil
        manualTimeout?.cancel()
        manualTimeout = nil
        manualPartial = ""
        manualSegments.removeAll()
        watch?.cancel()
        watch = nil
        recorded?.drop()
        recorded = nil
        earlierWords = nil
        collector = nil
        recordingNote = nil
        recognizing = false
        chosen = nil
        active = false
        finishing = false
    }
}
