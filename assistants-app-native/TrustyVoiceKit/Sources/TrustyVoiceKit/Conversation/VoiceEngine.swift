import AVFAudio
import os

/// Why: the system can remove the reply from the microphone's sound only when one engine does both.
/// What: an `AVAudioEngine` with voice processing, a microphone tap and a player. Each `start` builds a
/// new engine. The capture's queue and the conversation's queue both call it, so a lock guards the
/// engine; the player's callbacks take only the lock of `waiting`, because stopping the player waits for them.
/// Test: `anIdleEngineRefusesAudio`. The rest needs a real device; the simulator can abort the process
/// when it opens the microphone.
final class VoiceEngine: CaptureSource, @unchecked Sendable {
    private typealias Done = @Sendable (Bool) -> Void

    private let policy: AudioSessionPolicy
    private let format: AVAudioFormat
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

    private struct VoiceProcessingOff: LocalizedError {
        var errorDescription: String? { "The system left voice processing off." }
    }

    init(policy: AudioSessionPolicy, sampleRate: Double) {
        self.policy = policy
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
        processingFailure = nil
        let engine = AVAudioEngine()
        self.engine = engine
        self.receive = receive
        isPaused = false
        try policy.activate(AVAudioSession.sharedInstance())
        do {
            try engine.inputNode.setVoiceProcessingEnabled(true)
            guard engine.inputNode.isVoiceProcessingEnabled else { throw VoiceProcessingOff() }
        } catch {
            processingFailure = error
            throw error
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
        try run(engine, receive)
    }

    /// The reply's queued audio does not survive a restart; its owner is told.
    func restart() throws {
        let lost = takeWaiting()
        defer { lost.forEach { $0(false) } }
        lock.lock()
        defer { lock.unlock() }
        guard let engine, let receive else { throw MicrophoneSource.Failure.notStarted }
        player.stop()
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        try policy.activate(AVAudioSession.sharedInstance())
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
        guard let engine else { return }
        if let configuration { NotificationCenter.default.removeObserver(configuration) }
        configuration = nil
        session = nil
        receive = nil
        if player.engine != nil { player.stop() }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        self.engine = nil
        isPaused = false
        try policy.release(AVAudioSession.sharedInstance())
    }

    /// Call with the lock held.
    private func run(_ engine: AVAudioEngine, _ receive: @escaping @Sendable (SourceEvent) -> Void) throws {
        let input = engine.inputNode
        let hardware = input.outputFormat(forBus: 0)
        // installTap raises an uncatchable exception on an empty format.
        guard hardware.sampleRate > 0, hardware.channelCount > 0 else { throw MicrophoneSource.Failure.noInput }
        let drainer = TailDrain()
        self.drainer = drainer
        // Short buffers notice the user sooner. The system may choose a longer one.
        input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(hardware.sampleRate / 50), format: nil) {
            @Sendable buffer, time in
            guard let copy = Self.firstChannel(of: buffer) else { return }
            receive(.buffer(copy))
            let start = time.isHostTimeValid ? time.hostTime : mach_absolute_time()
            let length = AVAudioTime.hostTime(forSeconds: Double(buffer.frameLength) / buffer.format.sampleRate)
            drainer.received(until: start + length)
        }
        engine.prepare()
        try engine.start()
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
        guard !samples.isEmpty else { done(true); return }
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)),
              let target = buffer.floatChannelData?[0] else { throw PlaybackError.badFormat }
        buffer.frameLength = AVAudioFrameCount(samples.count)
        for (index, sample) in samples.enumerated() { target[index] = sample }
        lock.lock()
        defer { lock.unlock() }
        // A player on a stopped engine raises an uncatchable exception.
        guard let engine, engine.isRunning else { throw PlaybackError.notRunning }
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
