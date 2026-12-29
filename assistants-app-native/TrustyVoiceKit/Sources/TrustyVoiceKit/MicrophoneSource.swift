// Derived from Muesli for iOS, https://github.com/Muesli-HQ/muesli-ios
// base 38739a0b0f5b5e5948e3a42165dad27b900fb09a, Muesli/StreamingMeetingRecorder.swift,
// Muesli/AudioRecorder.swift and Muesli/AudioInputRouteManager.swift.
// Copyright (c) 2026 Pranav Hari. MIT License; full text in LICENSE-muesli-ios.
// Modifications Copyright (c) 2026 Bob Matsuoka.

import AVFAudio

/// Why: the one place that touches the audio hardware and the shared audio session.
/// What: an input-only `AVAudioEngine`. Each `start` builds a new engine, so nothing survives a
/// stop or a media services reset. Everything except `requestAccess` runs on the caller's queue.
/// Test: `stoppedMicrophoneCannotCompleteTheTail`. The rest needs a real device; the simulator
/// can abort the process when it opens the microphone. `AudioSessionPolicy`,
/// `TailDrain`, `SessionObserver` and `SpeechResampler` hold the logic that has tests.
final class MicrophoneSource: CaptureSource, @unchecked Sendable {
    private let policy: AudioSessionPolicy
    private var engine: AVAudioEngine?
    private var drainer = TailDrain()
    private var session: SessionObserver?
    private var configuration: (any NSObjectProtocol)?
    private var receive: (@Sendable (SourceEvent) -> Void)?

    enum Failure: LocalizedError {
        case noInput, outputEnabled, notStarted
        var errorDescription: String? {
            switch self {
            case .noInput: "No microphone input is available."
            case .outputEnabled: "The audio engine did not accept input-only operation."
            case .notStarted: "The microphone is not started."
            }
        }
    }

    init(policy: AudioSessionPolicy) { self.policy = policy }

    func requestAccess() async -> Bool {
        if AVAudioApplication.shared.recordPermission == .granted { return true }
        return await AVAudioApplication.requestRecordPermission()
    }

    func start(_ receive: @escaping @Sendable (SourceEvent) -> Void) throws {
        try policy.activate(AVAudioSession.sharedInstance())
        let engine = AVAudioEngine()
        self.engine = engine
        self.receive = receive
        session = SessionObserver(receive)
        configuration = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { note in
            // The engine stops itself when the hardware format changes. While it runs, nothing is wrong.
            guard let engine = note.object as? AVAudioEngine, !engine.isRunning else { return }
            receive(.configurationChanged)
        }
        try run(engine, receive)
    }

    func restart() throws {
        guard let engine, let receive else { throw Failure.notStarted }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        try policy.activate(AVAudioSession.sharedInstance())
        try run(engine, receive)
    }

    func drain(_ completion: @escaping @Sendable (Bool) -> Void) {
        // A stopped engine cannot have delivered audio up to this moment.
        guard let engine, engine.isRunning else { completion(false); return }
        drainer.wait(until: mach_absolute_time(), timeout: .seconds(1), completion)
    }

    func stop() throws {
        guard let engine else { return }
        if let configuration { NotificationCenter.default.removeObserver(configuration) }
        configuration = nil
        session = nil
        receive = nil
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        self.engine = nil
        try policy.release(AVAudioSession.sharedInstance())
    }

    private func run(_ engine: AVAudioEngine, _ receive: @escaping @Sendable (SourceEvent) -> Void) throws {
        let input = engine.inputNode
        // Capture only: the output side would need background playback privileges.
        input.auAudioUnit.isOutputEnabled = false
        let hardware = input.outputFormat(forBus: 0)
        // installTap raises an uncatchable exception on an empty format.
        guard hardware.sampleRate > 0, hardware.channelCount > 0 else { throw Failure.noInput }
        let drainer = TailDrain()
        self.drainer = drainer
        input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(hardware.sampleRate / 10), format: nil) {
            @Sendable buffer, time in
            // The engine reuses its buffer after this returns. NSCopying returns the same class.
            receive(.buffer(buffer.copy() as! AVAudioPCMBuffer))
            let start = time.isHostTimeValid ? time.hostTime : mach_absolute_time()
            let length = AVAudioTime.hostTime(forSeconds: Double(buffer.frameLength) / buffer.format.sampleRate)
            drainer.received(until: start + length)
        }
        engine.prepare()
        guard input.auAudioUnit.isInputEnabled, !input.auAudioUnit.isOutputEnabled else { throw Failure.outputEnabled }
        try engine.start()
    }
}
