import AVFAudio

/// Why: `StreamingCapture` already orders, converts and restarts microphone audio, and reports every loss.
/// What: `VoiceEngine` as the microphone of a `StreamingCapture`, and as the player.
/// Test: `missingEchoCancellationReachesTheCaller`, `conversationSessionUsesVoiceChat`; sound needs a device.
struct EngineVoiceAudio: VoiceAudio {
    private let engine: VoiceEngine
    private let microphone: CaptureAudio

    init(session: AudioSessionPolicy, sampleRate: Double, echo: EchoHandling = .systemRemoval) {
        engine = VoiceEngine(policy: session, sampleRate: sampleRate, echo: echo)
        microphone = CaptureAudio(capture: StreamingCapture(source: engine))
    }

    func requestAccess() async -> Bool { await microphone.requestAccess() }

    func start() async throws -> AsyncStream<DictationAudioEvent> {
        do { return try await microphone.start() } catch {
            throw Self.startError(error, voiceProcessing: engine.voiceProcessingFailure)
        }
    }

    func stop() async -> (any Error)? { await microphone.stop() }

    /// `voiceProcessing` is why echo cancellation is off, if that is what stopped the start.
    static func startError(_ error: any Error, voiceProcessing: (any Error)?) -> any Error {
        guard let voiceProcessing else { return error }
        return ConversationError.voiceProcessingUnavailable(.init(voiceProcessing),
                                                            sessionRelease: (error as? DictationError)?.releaseFailure)
    }

    #if os(macOS)
    var latency: VoiceLatency { engine.latency }
    var output: VoiceOutput { engine.output }
    #else
    var output: VoiceOutput { VoiceOutput() }
    var latency: VoiceLatency {
        let session = AVAudioSession.sharedInstance()
        let buffer = Duration.seconds(session.ioBufferDuration)
        return VoiceLatency(input: .seconds(session.inputLatency) + buffer, output: .seconds(session.outputLatency),
                            buffer: buffer)
    }
    #endif

    func play(_ samples: [Float], done: @escaping @Sendable (Bool) -> Void) throws {
        try engine.play(samples, done: done)
    }
    func pausePlayback() { engine.pausePlayback() }
    func resumePlayback() { engine.resumePlayback() }
    func stopPlayback() { engine.stopPlayback() }
}

#if os(iOS)
extension AudioSessionPolicy.Configuration {
    /// Voice chat asks the system for echo cancellation; the reply comes from the speaker.
    public static let conversation = AudioSessionPolicy.Configuration(
        category: .playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetoothHFP])
}
#endif
