import LocalSpeech

/// Why: a transcription screen is tested without sound, time or a model.
/// What: a `RollingTranscriber` that says what the test tells it. It keeps the rules of the real one: growing ids, times
/// that do not overlap, one end, and nothing after it. The end of the sound is a stop, a cancelled reader of the events is a
/// cancel, and a stop and each end terminate the stream of the app.
/// Test: `FakeRollingTranscriberTests`
@MainActor public final class FakeRollingTranscriber: HoldableTranscriber {
    /// The better texts for `stop`, by the ids of their segments. Other segments get an empty text, "no replacement".
    /// The ids of one group must follow each other.
    public var replacements: [(ids: [Int], text: String)] = []
    /// `stop` waits for `finish`, as in a long recording.
    public var holdsFinal = false
    /// As with the real one, a `stop` ends only when this is false.
    public var isHeld = false {
        didSet {
            holds.append(isHeld)
            if !isHeld, isStopping, !holdsFinal { finish() }
        }
    }
    /// Each value that `isHeld` got.
    public private(set) var holds: [Bool] = []
    public private(set) var memoryFrees = 0
    private var isStopping = false
    public private(set) var starts = 0
    /// Calls of the app only. The end of the sound and a cancelled reader do the same and are not counted.
    public private(set) var stops = 0
    public private(set) var cancels = 0
    /// Of the running recording, or of the last one.
    public private(set) var confirmed: [Segment] = []
    /// What came from the microphone of the app, in the same pieces and with the same end, for a test that reads it.
    public private(set) var audio: AsyncStream<[Float]>?
    public var isRunning: Bool { events != nil }
    private var events: AsyncStream<TranscriptEvent>.Continuation?
    private var listening: Task<Void, Never>?

    public init() {}

    public func start(_ audio: AsyncStream<[Float]>) -> AsyncStream<TranscriptEvent> {
        end(.cancelled)
        starts += 1
        confirmed = []
        let mine = starts
        let (copy, sound) = AsyncStream.makeStream(of: [Float].self)
        self.audio = copy
        listening = Task { [weak self] in
            for await samples in audio { sound.yield(samples) }
            sound.finish()
            if !Task.isCancelled { self?.soundEnded(mine) }
        }
        let (stream, events) = AsyncStream.makeStream(of: TranscriptEvent.self)
        self.events = events
        events.onTermination = { [weak self] reason in
            guard case .cancelled = reason else { return }
            Task { @MainActor [weak self] in self?.readerLeft(mine) }
        }
        events.yield(.started(engine: "Fake", model: "Fake 1", language: "en"))
        return stream
    }

    /// Each text becomes a segment of one second, one second after the last one.
    public func confirm(_ texts: String..., provisional: String = "") {
        guard isRunning else { return }
        let first = confirmed.count
        let new = texts.enumerated().map { index, text in
            let id = first + index + 1
            return Segment(id: id, start: Double(id * 2 - 2), end: Double(id * 2 - 1), text: text)
        }
        confirmed += new
        events?.yield(.update(confirmed: new, provisional: provisional))
    }

    public func show(provisional: String) { events?.yield(.update(confirmed: [], provisional: provisional)) }

    public func fail(_ failure: TranscriptEvent.Failure) { end(.failed(failure)) }

    /// The end after `stop`, when `holdsFinal` is set.
    public func finish() { end(.final(groups())) }

    public func freeMemory() { memoryFrees += 1 }

    public func stop() {
        guard isRunning, !isStopping else { return }
        stops += 1
        useAllSound()
    }

    private func useAllSound() {
        isStopping = true
        // From here on the microphone of the app takes nothing more, also while `final` is not there yet.
        listening?.cancel()
        if !holdsFinal, !isHeld { finish() }
    }

    private func soundEnded(_ start: Int) {
        if start == starts, isRunning, !isStopping { useAllSound() }
    }

    private func readerLeft(_ start: Int) {
        if start == starts { end(.cancelled) }
    }

    public func cancel() {
        guard isRunning else { return }
        cancels += 1
        end(.cancelled)
    }

    private func end(_ event: TranscriptEvent) {
        events?.yield(event)
        events?.finish()
        events = nil
        isStopping = false
        listening?.cancel()
        listening = nil
    }

    private func groups() -> [FinalGroup] {
        var groups: [FinalGroup] = [], index = 0
        while index < confirmed.count {
            let first = confirmed[index]
            let found = replacements.first { $0.ids.first == first.id }
            let last = confirmed[min(index + max(found?.ids.count ?? 1, 1), confirmed.count) - 1]
            groups.append(FinalGroup(liveIDs: Array(first.id...last.id), start: first.start, end: last.end, text: found?.text ?? ""))
            index += last.id - first.id + 1
        }
        return groups
    }
}
