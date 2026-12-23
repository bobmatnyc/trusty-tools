import AVFAudio
import Foundation

/// Streams the gateway's signed 24 kHz PCM into either the conversation's
/// echo-cancelled graph or a playback-only graph. All graph mutations are serialized.
@MainActor
final class PhoneSpeechOutput {
    private let engine: AVAudioEngine
    private let player: AVAudioPlayerNode
    private let ownsEngine: Bool
    private let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
    private var generation: UUID?
    private var task: Task<Void, Error>?
    private var played: AsyncStream<Void>.Continuation?
    private var scheduledFrames = 0
    private var paused = false
    private var activated = false

    init(engine: AVAudioEngine, player: AVAudioPlayerNode) {
        self.engine = engine
        self.player = player
        ownsEngine = false
    }

    init() {
        engine = AVAudioEngine()
        player = AVAudioPlayerNode()
        ownsEngine = true
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: format)
    }

    /// Plays each passage `next` hands out, in order, in one playback generation (#13694).
    /// The next passage's synthesis starts while earlier audio is still playing.
    func speak(next: @escaping @MainActor () async -> String?, api: ChatAPI,
               onRequest: @escaping @MainActor () -> Void = {},
               beforePlay: @escaping @MainActor () -> Void, onSpeechPlayed: @escaping @MainActor (ContinuousClock.Instant) -> Void) async throws {
        stop()
        try Task.checkCancellation()
        let id = UUID()
        generation = id
        let (events, writer) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
        played = writer
        var playbackStarted = false
        var foundSpeech = false
        let stream = Task {
            while let text = await next() {
                try Task.checkCancellation()
                guard generation == id else { throw CancellationError() }
                guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
                onRequest()
                try await api.speak(text) { [self] data in
                    // Backpressure keeps only about two seconds of PCM in AVAudioEngine.
                    if scheduledFrames >= 48_000 {
                        for await _ in events where scheduledFrames < 48_000 { break }
                    }
                    try Task.checkCancellation()
                    guard generation == id else { throw CancellationError() }
                    if !playbackStarted { beforePlay(); playbackStarted = true }
                    guard data.count <= 8192, data.count.isMultiple(of: 2) else {
                        throw ChatError("Marin sent an invalid audio frame.")
                    }
                    if !foundSpeech, let end = Self.signalPrefixBytes(data) {
                        foundSpeech = true
                        try enqueue(Data(data.prefix(end)), id: id, playedSpeech: onSpeechPlayed)
                        if end < data.count {
                            try enqueue(Data(data.dropFirst(end)), id: id, playedSpeech: nil)
                        }
                    } else {
                        try enqueue(data, id: id, playedSpeech: nil)
                    }
                }
            }
            if scheduledFrames > 0 {
                for await _ in events where scheduledFrames == 0 { break }
            }
            try Task.checkCancellation()
        }
        task = stream
        defer { if generation == id { stop() } }
        try await withTaskCancellationHandler {
            try await stream.value
        } onCancel: {
            stream.cancel()
            Task { @MainActor [weak self] in
                if self?.generation == id { self?.stop() }
            }
        }
    }

    // Reject silence and very low-level leading noise before marking audio played.
    static func hasSignal(_ data: Data) -> Bool { signalPrefixBytes(data) != nil }

    static func signalPrefixBytes(_ data: Data) -> Int? {
        data.withUnsafeBytes { bytes in
            var above = 0
            for i in 0..<(bytes.count / 2) {
                let sample = Int16(littleEndian: bytes.loadUnaligned(fromByteOffset: 2 * i, as: Int16.self))
                if abs(Int(sample)) > 200 { above += 1 }
                if above >= 12 { return (i + 1) * 2 }
            }
            return nil
        }
    }

    private func enqueue(_ data: Data, id: UUID, playedSpeech: (@MainActor (ContinuousClock.Instant) -> Void)?) throws {
        guard !data.isEmpty, data.count <= 8192, data.count.isMultiple(of: 2) else {
            throw ChatError("Marin sent an invalid audio frame.")
        }
        let count = data.count / 2
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count)),
              let target = buffer.floatChannelData?[0] else { throw ChatError("Couldn’t prepare voice playback.") }
        buffer.frameLength = AVAudioFrameCount(count)
        data.withUnsafeBytes { bytes in
            for index in 0..<count {
                let sample = bytes.loadUnaligned(fromByteOffset: index * 2, as: Int16.self)
                target[index] = Float(Int16(littleEndian: sample)) / 32768
            }
        }
        if ownsEngine && !engine.isRunning {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.playback, mode: .spokenAudio)
            try session.setActive(true)
            activated = true
            try engine.start()
        }
        guard engine.isRunning else { throw ChatError("Voice playback was interrupted.") }
        scheduledFrames += count
        player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { @Sendable [weak self] _ in
            let playedAt = ContinuousClock.now
            Task { @MainActor in
                guard let self, self.generation == id else { return }
                playedSpeech?(playedAt)
                self.scheduledFrames -= count
                self.played?.yield(())
            }
        }
        if !paused && !player.isPlaying { player.play() }
    }

    func setPaused(_ value: Bool) {
        paused = value
        guard generation != nil, engine.isRunning else { return }
        if value { player.pause() }
        else if scheduledFrames > 0 { player.play() }
    }

    func stop() {
        guard generation != nil else { return }
        generation = nil
        task?.cancel()
        task = nil
        played?.finish()
        played = nil
        player.stop()
        scheduledFrames = 0
        paused = false
        if ownsEngine {
            engine.stop()
            if activated {
                try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
                activated = false
            }
        }
    }
}
