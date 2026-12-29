import LocalSpeech

/// Why: a transcription screen is tested without sound, time or a model.
/// What: a `RollingTranscriber` that says what the test tells it. It keeps the rules of the real one: growing ids, times
/// that do not overlap, one end, and nothing after it.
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
    public private(set) var stops = 0
    public private(set) var cancels = 0
    /// Of the running recording, or of the last one.
    public private(set) var confirmed: [Segment] = []
    /// The microphone of the app, for a test that reads it. Nothing here does.
    public private(set) var audio: AsyncStream<[Float]>?
    public var isRunning: Bool { events != nil }
    private var events: AsyncStream<TranscriptEvent>.Continuation?

    public init() {}

    public func start(_ audio: AsyncStream<[Float]>) -> AsyncStream<TranscriptEvent> {
        end(.cancelled)
        starts += 1
        confirmed = []
        self.audio = audio
        let (stream, events) = AsyncStream.makeStream(of: TranscriptEvent.self)
        self.events = events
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
        isStopping = true
        if !holdsFinal, !isHeld { finish() }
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
