import Accelerate

/// Why: words are lost when audio falls between two recognition requests.
/// What: gives every sample to the running request and keeps the last second given. A request that
/// ended without any text may have cut the start of a word, so the next one gets that second again.
/// Test: `audioAcrossRequestsReachesOneOfThem`, `aRequestWithoutTextGivesItsLastSecondToTheNext`
struct RecognitionFeed {
    /// `signal` is sound that is not digital silence, as a Bluetooth input may send at first.
    enum Arrival { case nothing, silence, signal }

    private(set) var arrival = Arrival.nothing
    /// When the last loud sound came.
    private(set) var voiced: Duration?
    private var request: (any RecognitionRequest)?
    private var hasText = false
    private var given: [[Float]] = []
    private var givenCount = 0
    private static let keptCount = Int(StreamingCapture.sampleRate)

    mutating func append(_ samples: [Float], at now: Duration) {
        guard !samples.isEmpty else { return }
        let rms = vDSP.rootMeanSquare(samples)
        if arrival != .signal { arrival = rms > 0.000_001 ? .signal : .silence }
        if rms > 0.008 { voiced = now }
        give(samples)
    }

    /// `next` takes over in one step. Returns the request it replaced, for the caller to cancel,
    /// or nil when that one had ended.
    mutating func replace(with next: any RecognitionRequest) -> (any RecognitionRequest)? {
        let previous = request
        let replay = previous == nil && !hasText ? given : []
        request = next
        hasText = false
        given = []
        givenCount = 0
        for samples in replay { give(samples) }
        return previous
    }

    /// The running request reported words.
    mutating func noteText() { hasText = true }

    /// The recognizer ended the running request.
    mutating func requestEnded() {
        request?.endAudio()
        request = nil
    }

    /// No more audio comes; the running request may still answer.
    func endAudio() { request?.endAudio() }

    mutating func cancel() {
        request?.cancel()
        request = nil
    }

    private mutating func give(_ samples: [Float]) {
        request?.append(samples)
        given.append(samples)
        givenCount += samples.count
        while givenCount > Self.keptCount, given.count > 1 { givenCount -= given.removeFirst().count }
    }
}
