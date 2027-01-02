/// A finished piece of the text, in seconds from the start of the recording. It never changes.
public struct Segment: Equatable, Sendable, Identifiable {
    /// Grows from segment to segment.
    public let id: Int
    public let start: Double
    public let end: Double
    public let text: String

    public init(id: Int, start: Double, end: Double, text: String) {
        self.id = id
        self.start = start
        self.end = end
        self.text = text
    }
}

/// The better text of one or more segments. The app replaces all of them with this one text, or none when the user edited one.
/// Changes are not marked, and no word is lost or doubled: each word of the last pass is in exactly one group.
public struct FinalGroup: Equatable, Sendable {
    /// One or more, one after the other. Each confirmed id is in exactly one group, and the groups are in order.
    public let liveIDs: [Int]
    /// The start of the first segment and the end of the last one.
    public let start: Double
    public let end: Double
    /// Empty means "no replacement", never "delete".
    public let text: String

    public init(liveIDs: [Int], start: Double, end: Double, text: String) {
        self.liveIDs = liveIDs
        self.start = start
        self.end = end
        self.text = text
    }
}

public enum TranscriptEvent: Equatable, Sendable {
    public enum Failure: Error, Equatable, Sendable {
        /// Not on this device, or not loaded.
        case modelMissing
        case modelDamaged
        /// With the code of the first error, for a log.
        case engine(code: Int)
    }

    /// The first event.
    case started(engine: String, model: String, language: String)
    /// Only the new segments, and the whole text after the last segment.
    case update(confirmed: [Segment], provisional: String)
    /// After `stop`. The stream ends.
    case final([FinalGroup])
    /// The stream ends without `final`. Every confirmed segment stays valid.
    case failed(Failure)
    /// The stream ends without `final`.
    case cancelled
}

/// Why: the user reads the text while they speak.
/// What: one recording at a time. A second `start` cancels the first recording.
/// Test: `RollingLoopTests`; `FakeRollingTranscriber` stands in for it.
@MainActor public protocol RollingTranscriber {
    /// 16 kHz, mono, -1...1. The end of `audio` counts as a `stop`. After each end nothing takes sound any more, and `audio`
    /// is terminated: its `onTermination` comes. When the task that reads the events is cancelled, it is a `cancel`. When a
    /// reader breaks off and somebody still has the stream, nothing ends. When nobody has it any more, Swift probably makes
    /// it a `cancel` too, but does not promise it. So the app calls `cancel` itself.
    func start(_ audio: AsyncStream<[Float]>) -> AsyncStream<TranscriptEvent>
    /// Uses all sound given so far; `audio` is terminated now and not only at the end. The last words come as an `update`,
    /// then `final`. Does nothing after the end.
    func stop()
    /// Answers at once, also after `stop`. Does nothing after the end.
    func cancel()
}

/// Why: an app may not compute in the background, and a hot device must rest. The recording goes on.
/// What: a `RollingTranscriber` that can wait. With more than one reason to wait, the app joins them.
/// Test: `HoldTests`
@MainActor public protocol HoldableTranscriber: RollingTranscriber, AnyObject {
    /// While it is true no pass starts, and the sound is kept. Then the passes catch up. It may change at any time, also
    /// before `start`, and it stays for the next recording. A pass that runs already goes on; if it fails, it is tried
    /// again later and does not count. After a `stop` the `final` comes when nothing is held any more. `cancel` never waits.
    /// After ten seconds of a hold a shared model is given back, and loaded again after the hold.
    var isHeld: Bool { get set }
    /// Gives a shared model back now, when iOS says that memory is short. For a hold only: without one the next pass would
    /// load the model again, so set `isHeld` first. A model that the app asked for itself also needs its `release`.
    func freeMemory()
}

/// A `Recognizer` that says when it heard each word. This is all that differs between the engines.
public protocol TimedRecognizer: Recognizer {
    /// In order, in seconds from the first sample. An error, never an empty list, when the recognition failed: another part
    /// of the sound is tried then.
    func words(of samples: [Float]) async throws -> [(text: String, start: Double, end: Double)]
}
