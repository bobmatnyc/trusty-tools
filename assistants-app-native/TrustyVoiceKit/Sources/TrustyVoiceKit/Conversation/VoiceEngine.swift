import AVFAudio
import os

/// Why: the system can remove the reply from the microphone's sound only when one engine does both.
/// What: an `AVAudioEngine` with voice processing, a microphone tap and a player. Each `start` builds a
/// new engine. The capture's queue and the conversation's queue both call it, so a lock guards the
/// engine; the player's callbacks take only the lock of `waiting`, because stopping the player waits for them.
/// On a Mac a start that fails with voice processing is tried once more with the other `VoiceSetup`.
/// Test: `anIdleEngineRefusesAudio`. The rest needs a real device; the simulator can abort the process
/// when it opens the microphone.
final class VoiceEngine: CaptureSource, @unchecked Sendable {
    private typealias Done = @Sendable (Bool) -> Void

    private let policy: AudioSessionPolicy
    private let echo: EchoHandling
    private let format: AVAudioFormat
    private let clock = SystemDictationClock()
    private let lock = NSLock()
    // All are guarded by lock.
    private var engine: AVAudioEngine?
    private var player = AVAudioPlayerNode()
    private var isPaused = false
    private var drainer = TailDrain()
    private var session: SessionObserver?
    private var configuration: (any NSObjectProtocol)?
    private var receive: (@Sendable (SourceEvent) -> Void)?
    private var processingFailure: (any Error)?
    /// Audio that the player has not played yet.
    private let waiting = OSAllocatedUnfairLock<[UUID: Done]>(initialState: [:])
    private let mute = OSAllocatedUnfairLock(initialState: ReplyMute())
    #if os(macOS)
    /// The delays since the last start. Read by the conversation, which must not wait for `lock`.
    private let delays = OSAllocatedUnfairLock(initialState: VoiceLatency())
    var latency: VoiceLatency { delays.withLock { $0 } }
    private let outputs = MacOutput()
    /// How the two sides of the voice unit are set. Guarded by lock.
    private var setup = VoiceSetup.unitFormat
    private let log = Logger(subsystem: "TrustyVoiceKit", category: "conversation")
    var output: VoiceOutput { outputs.current }
    #endif

    private struct VoiceProcessingOff: LocalizedError {
        var errorDescription: String? { "The system left voice processing off." }
    }

    init(policy: AudioSessionPolicy, sampleRate: Double, echo: EchoHandling = .systemRemoval) {
        self.policy = policy
        self.echo = echo
        format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: 1)!
    }

    /// Why the last start could not enable echo cancellation, if that was the reason.
    var voiceProcessingFailure: (any Error)? { lock.withLock { processingFailure } }

    // MARK: Microphone

    func requestAccess() async -> Bool {
        if AVAudioApplication.shared.recordPermission == .granted { return true }
        return await AVAudioApplication.requestRecordPermission()
    }

    func start(_ receive: @escaping @Sendable (SourceEvent) -> Void) throws {
        lock.lock()
        defer { lock.unlock() }
        self.receive = receive
        isPaused = false
        #if os(macOS)
        // Without an output the engine can raise an uncatchable exception.
        if case .noOutput(let name) = outputs.readNow().problem { throw UnheardReply.noOutput(name) }
        setup = .unitFormat
        do { try open(receive) } catch {
            guard processingFailure != nil else { throw error }
            closeEngine()
            setup = .oneChannel
            try open(receive)
        }
        #else
        try open(receive)
        #endif
    }

    /// One try with a new engine. Call with the lock held.
    private func open(_ receive: @escaping @Sendable (SourceEvent) -> Void) throws {
        processingFailure = nil
        let engine = AVAudioEngine()
        self.engine = engine
        try policy.activateShared()
        if echo == .systemRemoval {
            do {
                try engine.inputNode.setVoiceProcessingEnabled(true)
                guard engine.inputNode.isVoiceProcessingEnabled else { throw VoiceProcessingOff() }
            } catch {
                processingFailure = error
                #if os(macOS)
                logFormats(engine, error)
                #endif
                throw error
            }
            #if os(macOS)
            // Other apps stay as loud as macOS allows.
            engine.inputNode.voiceProcessingOtherAudioDuckingConfiguration =
                .init(enableAdvancedDucking: false, duckingLevel: .min)
            #endif
        }
        player = AVAudioPlayerNode()
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: format)
        session = SessionObserver(receive)
        configuration = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { note in
            guard let engine = note.object as? AVAudioEngine, !engine.isRunning else { return }
            receive(.configurationChanged)
        }
        do { try run(engine, receive) } catch {
            #if os(macOS)
            // The Mac says only here that its microphone and speaker do not work together with voice processing.
            if echo == .systemRemoval, !(error is MicrophoneSource.Failure) {
                processingFailure = error
                logFormats(engine, error)
            }
            #endif
            throw error
        }
    }

    /// The reply's queued audio does not survive a restart; its owner is told.
    func restart() throws {
        let lost = takeWaiting()
        defer { lost.forEach { $0(false) } }
        lock.lock()
        defer { lock.unlock() }
        #if os(macOS)
        // Before the owner of the lost audio asks which speaker is in use now.
        defer { outputs.readNow() }
        #endif
        guard let engine, let receive else { throw MicrophoneSource.Failure.notStarted }
        player.stop()
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        try policy.activateShared()
        try run(engine, receive)
    }

    func drain(_ completion: @escaping @Sendable (Bool) -> Void) {
        let current = lock.withLock { engine?.isRunning == true ? drainer : nil }
        guard let current else { completion(false); return }
        current.wait(until: mach_absolute_time(), timeout: .seconds(1), completion)
    }

    func stop() throws {
        let lost = takeWaiting()
        defer { lost.forEach { $0(false) } }
        lock.lock()
        defer { lock.unlock() }
        receive = nil
        guard engine != nil else { return }
        closeEngine()
        isPaused = false
        try policy.releaseShared()
    }

    /// Call with the lock held.
    private func closeEngine() {
        if let configuration { NotificationCenter.default.removeObserver(configuration) }
        configuration = nil
        session = nil
        guard let engine else { return }
        if player.engine != nil { player.stop() }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        self.engine = nil
    }

    #if os(macOS)
    /// The engine must be stopped. The connection is made anew at each start, because a new device can bring other formats.
    /// Returns the format for the tap.
    private func matchSides(of engine: AVAudioEngine) -> AVAudioFormat? {
        let formats = setup.formats(hardware: .init(engine.inputNode.inputFormat(forBus: 0)),
                                    unit: .init(engine.inputNode.outputFormat(forBus: 0)))
        engine.connect(engine.mainMixerNode, to: engine.outputNode, format: formats.speaker.audioFormat)
        return formats.microphone?.audioFormat
    }

    /// Numbers only, never what was said.
    private func logFormats(_ engine: AVAudioEngine, _ error: any Error) {
        let microphone = SoundFormat(engine.inputNode.outputFormat(forBus: 0)), speaker = SoundFormat(engine.outputNode.inputFormat(forBus: 0))
        let devices = "\(SoundFormat(engine.inputNode.inputFormat(forBus: 0))) and \(SoundFormat(engine.outputNode.outputFormat(forBus: 0)))"
        let cause = error as NSError
        log.error("""
            Echo removal did not start, set-up \(String(describing: self.setup), privacy: .public), \(cause.domain, privacy: .public) \
            \(cause.code, privacy: .public). App side: microphone \(microphone.description, privacy: .public), \
            speaker \(speaker.description, privacy: .public). Devices: \(devices, privacy: .public).
            """)
    }
    #endif

    /// Call with the lock held.
    private func run(_ engine: AVAudioEngine, _ receive: @escaping @Sendable (SourceEvent) -> Void) throws {
        let input = engine.inputNode
        let hardware = input.outputFormat(forBus: 0)
        // installTap raises an uncatchable exception on an empty format.
        guard hardware.sampleRate > 0, hardware.channelCount > 0 else { throw MicrophoneSource.Failure.noInput }
        #if os(macOS)
        guard input.inputFormat(forBus: 0).sampleRate > 0 else { throw MicrophoneSource.Failure.noInput }
        let tapFormat = echo == .systemRemoval ? matchSides(of: engine) : nil
        #else
        let tapFormat: AVAudioFormat? = nil
        #endif
        let drainer = TailDrain()
        self.drainer = drainer
        // Short buffers notice the user sooner. The system may choose a longer one.
        input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(hardware.sampleRate / 50), format: tapFormat) {
            @Sendable [echo, waiting, mute, clock] buffer, time in
            guard let copy = Self.firstChannel(of: buffer) else { return }
            if echo == .noInterruption {
                let isPlaying = waiting.withLock { !$0.isEmpty }, now = clock.now
                if mute.withLock({ $0.isOn(isPlaying: isPlaying, at: now) }) { Self.silence(copy) }
            }
            receive(.buffer(copy))
            let start = time.isHostTimeValid ? time.hostTime : mach_absolute_time()
            let length = AVAudioTime.hostTime(forSeconds: Double(buffer.frameLength) / buffer.format.sampleRate)
            drainer.received(until: start + length)
        }
        engine.prepare()
        try engine.start()
        #if os(macOS)
        let buffer = Duration.milliseconds(20)
        let now = VoiceLatency(input: .seconds(input.presentationLatency) + buffer,
                               output: .seconds(engine.outputNode.presentationLatency), buffer: buffer)
        delays.withLock { $0 = now }
        #endif
    }

    static func silence(_ buffer: AVAudioPCMBuffer) {
        guard let samples = buffer.floatChannelData?[0] else { return }
        for frame in 0..<Int(buffer.frameLength) { samples[frame] = 0 }
    }

    /// Voice processing may add channels of its own; the first one is the cleaned voice.
    static func firstChannel(of buffer: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        guard let source = buffer.floatChannelData?[0], buffer.frameLength > 0,
              let format = AVAudioFormat(standardFormatWithSampleRate: buffer.format.sampleRate, channels: 1),
              let copy = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: buffer.frameLength),
              let target = copy.floatChannelData?[0] else { return nil }
        copy.frameLength = buffer.frameLength
        for frame in 0..<Int(buffer.frameLength) { target[frame] = source[frame * buffer.stride] }
        return copy
    }

    // MARK: Player

    func play(_ samples: [Float], done: @escaping @Sendable (Bool) -> Void) throws {
        // `ReplyCore.received` lets no empty block through.
        guard !samples.isEmpty else { done(true); return }
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)),
              let target = buffer.floatChannelData?[0] else { throw PlaybackError.badFormat }
        buffer.frameLength = AVAudioFrameCount(samples.count)
        for (index, sample) in samples.enumerated() { target[index] = sample }
        lock.lock()
        defer { lock.unlock() }
        // A player on a stopped engine raises an uncatchable exception.
        guard let engine, engine.isRunning else {
            #if os(macOS)
            outputs.readNow()
            #endif
            throw PlaybackError.notRunning
        }
        let id = UUID()
        waiting.withLock { $0[id] = done }
        player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { @Sendable [waiting] _ in
            waiting.withLock { $0.removeValue(forKey: id) }?(true)
        }
        if !isPaused, !player.isPlaying { player.play() }
    }

    func pausePlayback() {
        lock.withLock {
            isPaused = true
            if engine?.isRunning == true { player.pause() }
        }
    }

    func resumePlayback() {
        lock.withLock {
            isPaused = false
            if engine?.isRunning == true { player.play() }
        }
    }

    func stopPlayback() {
        _ = takeWaiting()
        lock.withLock {
            isPaused = false
            if engine != nil, player.engine != nil { player.stop() }
        }
    }

    /// Later callbacks of the player then find nothing to report.
    private func takeWaiting() -> [Done] {
        waiting.withLock { state in
            defer { state = [:] }
            return Array(state.values)
        }
    }
}

#if os(macOS)
private extension SoundFormat {
    init(_ format: AVAudioFormat) { self.init(rate: format.sampleRate, channels: format.channelCount) }
    /// Float samples, one block for each channel. `VoiceSetup` gives one or two channels only.
    var audioFormat: AVAudioFormat? { AVAudioFormat(standardFormatWithSampleRate: rate, channels: channels) }
}
#endif
