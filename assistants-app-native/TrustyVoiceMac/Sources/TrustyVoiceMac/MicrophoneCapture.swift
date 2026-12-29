import AVFAudio
import VoiceMacCore

/// The stream keeps sound until it is read, so no word is lost while recognition starts.
struct LiveSound: Sound { let pieces: AsyncStream<SoundPiece> }

/// Why: TrustyVoiceKit's capture is built on `AVAudioSession`, which macOS does not have.
/// What: an `AVAudioEngine` with one tap and no file. It reuses the kit's `TailDrain`, so the end of
/// the last word arrives.
/// Test: physical, check 1 of the checks page; `FakeMicrophone` stands in for it in tests.
@MainActor final class MicrophoneCapture: Microphone {
    private var input: InputEngine?

    func start(levels: @escaping @MainActor (Levels) -> Void,
               broke: @escaping @MainActor () -> Void) async throws -> any Sound {
        stop()
        let (pieces, output) = AsyncStream.makeStream(of: SoundPiece.self)
        let input = InputEngine(fork: SoundFork(recognition: output) { await levels($0) },
                                broke: { Task { @MainActor in broke() } })
        self.input = input
        do {
            try await input.start()
        } catch {
            if self.input === input { self.input = nil }
            throw error
        }
        // A `stop` meanwhile has closed this input.
        guard self.input === input else { throw CancellationError() }
        return LiveSound(pieces: pieces)
    }

    @discardableResult func stop() -> Task<Void, Never> {
        let input = input
        self.input = nil
        return Task { await input?.stop() }
    }
}

/// Opening an input can take a second with Bluetooth, so everything runs on its own queue.
private final class InputEngine: @unchecked Sendable {
    enum Failure: Error { case noInput }

    private let queue = DispatchQueue(label: "io.trusty.voice.mac.microphone", qos: .userInitiated)
    private let fork: SoundFork
    private let broke: @Sendable () -> Void
    // Used on `queue` only.
    private var engine: AVAudioEngine?
    private var drainer = TailDrain()
    private var observer: (any NSObjectProtocol)?
    private var restartsLeft = 5
    private var isStopping = false

    init(fork: SoundFork, broke: @escaping @Sendable () -> Void) {
        self.fork = fork
        self.broke = broke
    }

    func start() async throws {
        try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, any Error>) in
            queue.async { done.resume(with: Result { try self.open() }) }
        }
    }

    func stop() async {
        await withCheckedContinuation { done in
            queue.async {
                self.isStopping = true
                let close: @Sendable () -> Void = {
                    self.close()
                    self.fork.finish()
                    done.resume()
                }
                guard let engine = self.engine, engine.isRunning else { return close() }
                self.drainer.wait(until: mach_absolute_time(), timeout: .milliseconds(500)) { _ in
                    self.queue.async(execute: close)
                }
            }
        }
    }

    private func open() throws {
        // A stop can reach the queue before the start does.
        guard !isStopping else { throw CancellationError() }
        let engine = AVAudioEngine()
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        // installTap raises an uncatchable exception on an empty format.
        guard format.sampleRate > 0, format.channelCount > 0 else { throw Failure.noInput }
        let drainer = TailDrain()
        let fork = fork
        input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(format.sampleRate / 10), format: nil) {
            @Sendable buffer, time in
            fork.send(buffer)
            let start = time.isHostTimeValid ? time.hostTime : mach_absolute_time()
            drainer.received(until: start + AVAudioTime.hostTime(forSeconds: Double(buffer.frameLength) / buffer.format.sampleRate))
        }
        observer = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { [weak self] _ in
            guard let self else { return }
            queue.async { self.reopen() }
        }
        self.engine = engine
        self.drainer = drainer
        engine.prepare()
        do {
            try engine.start()
        } catch {
            close()
            throw error
        }
    }

    /// The engine stops itself when the input device or its format changes.
    private func reopen() {
        guard !isStopping, let engine, !engine.isRunning else { return }
        close()
        restartsLeft -= 1
        guard restartsLeft >= 0, (try? open()) != nil else { return broke() }
    }

    private func close() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
        engine = nil
    }
}
