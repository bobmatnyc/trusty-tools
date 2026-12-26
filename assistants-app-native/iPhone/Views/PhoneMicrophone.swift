import AVFAudio
import Foundation
import Speech

enum PhoneMicrophoneEvent {
    /// The voice processor heard speech while its microphone output was muted.
    case speech
    case failed(String)
}

/// Why: #14218: the start of the microphone decides which first words are lost, and it needs a device.
/// What: the steps from the tap to running audio, so tests can put a made-up microphone in their place.
/// Test: `PhoneDictationStartTests`.
@MainActor protocol PhoneMicrophone: AnyObject {
    var isRunning: Bool { get }
    /// Work that can be done before the tap. It must not ask for permission, activate audio or record.
    func prepare()
    func authorize() async throws
    /// Nil only in tests.
    func recognizer(dictation: Bool) throws -> SFSpeechRecognizer?
    /// Starts audio into `input`. `ready` runs just before the first buffer can come.
    func open(_ id: UUID, input: PhoneVoiceInput, ready: () -> Void,
              events: @escaping @MainActor (PhoneMicrophoneEvent) -> Void) async throws
    func mute(_ muted: Bool)
    func close(_ id: UUID)
}

/// The microphone of the iPhone, on the engine that also plays the spoken reply.
@MainActor final class PhoneEngineMicrophone: PhoneMicrophone {
    private let engine: AVAudioEngine
    private let player: AVAudioPlayerNode
    private var speech: SFSpeechRecognizer?
    private var observers: [NSObjectProtocol] = []
    private var tapInstalled = false

    init(engine: AVAudioEngine, player: AVAudioPlayerNode) {
        self.engine = engine
        self.player = player
    }

    var isRunning: Bool { engine.isRunning }

    func prepare() {
        #if !targetEnvironment(simulator)
        if speech == nil { speech = Self.makeRecognizer() }
        #endif
    }

    func authorize() async throws {
        let allowed: Bool
        if AVAudioApplication.shared.recordPermission == .granted { allowed = true }
        else { allowed = await AVAudioApplication.requestRecordPermission() }
        guard allowed else { throw ChatError("Allow microphone access in Settings to use voice.") }
        try Task.checkCancellation()
        let status = SFSpeechRecognizer.authorizationStatus() == .authorized ? .authorized : await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { @Sendable value in continuation.resume(returning: value) }
        }
        guard status == .authorized else { throw ChatError("Allow speech recognition in Settings to use voice.") }
    }

    private static func makeRecognizer() -> SFSpeechRecognizer? {
        SFSpeechRecognizer(locale: Locale(identifier: "en-US"))
    }

    func recognizer(dictation: Bool) throws -> SFSpeechRecognizer? {
        #if targetEnvironment(simulator)
        // Simulator can advertise a healthy input and abort the process
        // when RemoteIO initializes. Report the limitation before touching it.
        throw ChatError("Use a physical device for live voice. Simulator microphone capture is unavailable.")
        #else
        guard let found = speech ?? Self.makeRecognizer(), found.isAvailable else {
            speech = nil
            throw ChatError("Speech recognition is unavailable. Try again when it’s available.")
        }
        speech = found
        if !dictation && !found.supportsOnDeviceRecognition {
            throw ChatError("Hands-free voice requires on-device English speech recognition.")
        }
        return found
        #endif
    }

    func open(_ id: UUID, input: PhoneVoiceInput, ready: () -> Void,
              events: @escaping @MainActor (PhoneMicrophoneEvent) -> Void) async throws {
        do {
            try await PhoneAudioRoute.shared.activate(for: id)
            try Task.checkCancellation()
            try await start(input: input, ready: ready, events: events)
        } catch {
            PhoneAudioRoute.shared.release(id) // A cancelled start may have activated after its `close`.
            throw error
        }
    }

    /// Returns at once when the route is ready; only a route that is still changing makes it wait.
    private func waitForAudioRoute(_ ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(2)
        while !ready() {
            try Task.checkCancellation()
            guard ContinuousClock.now < deadline else {
                throw ChatError("The microphone route didn’t become ready. Check the selected audio input and try again.")
            }
            try await Task.sleep(for: .milliseconds(10))
        }
        try Task.checkCancellation()
    }

    private func start(input: PhoneVoiceInput, ready: () -> Void,
                       events: @escaping @MainActor (PhoneMicrophoneEvent) -> Void) async throws {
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
        node.isVoiceProcessingInputMuted = false
        _ = node.setMutedSpeechActivityEventListener { @Sendable event in
            guard event == .started else { return }
            Task { @MainActor in events(.speech) }
        }
        node.installTap(onBus: 0, bufferSize: 960, format: nil) { @Sendable buffer, _ in input.receive(buffer) }
        tapInstalled = true
        // Attach recognition before the first hardware buffer arrives.
        ready()
        engine.prepare()
        try engine.start()
        let center = NotificationCenter.default
        observers.append(center.addObserver(forName: AVAudioSession.interruptionNotification, object: session, queue: nil) { @Sendable note in
            guard let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt, raw == AVAudioSession.InterruptionType.began.rawValue else { return }
            Task { @MainActor in events(.failed("Voice paused for an audio interruption.")) }
        })
        observers.append(center.addObserver(forName: AVAudioSession.routeChangeNotification, object: session, queue: nil) { @Sendable note in
            guard let raw = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt, raw == AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue else { return }
            Task { @MainActor in events(.failed("Audio device disconnected. Tap voice to resume.")) }
        })
    }

    func mute(_ muted: Bool) {
        if tapInstalled { engine.inputNode.isVoiceProcessingInputMuted = muted }
    }

    func close(_ id: UUID) {
        if tapInstalled {
            _ = engine.inputNode.setMutedSpeechActivityEventListener(nil)
            engine.inputNode.isVoiceProcessingInputMuted = false
            engine.inputNode.removeTap(onBus: 0)
            tapInstalled = false
        }
        if engine.isRunning { engine.stop() }
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        PhoneAudioRoute.shared.release(id)
    }
}
