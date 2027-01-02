/// Why: one pass can fail although the engine is well, for example when the words of a text do not fit its sound. The same
/// sound would fail again.
/// What: the window after a failed pass. It is a longer one as long as there is more sound. A window that cannot grow is
/// tried shorter, three times at most. Then, or at once without a good model, the error goes on: no sound is left out.
/// Test: `RollingRetryTests`
struct RollingRetry {
    /// Shorter windows could cut one word at both ends.
    private static let shortest = 4 * RollingRules.rate
    /// The longest and the last window that failed. All start at the same place.
    private var longest: Range<Int>?
    private var last: Range<Int>?
    private var error: (any Error)?

    var isFailing: Bool { last != nil }

    /// `whole` is the window without a failure before.
    func window(_ whole: Range<Int>) throws -> (samples: Range<Int>, isShortened: Bool) {
        guard let longest, let last, let error, whole.upperBound <= longest.upperBound else { return (whole, false) }
        let count = last.count * 2 / 3
        guard count >= Self.shortest else { throw error }
        return (last.lowerBound..<last.lowerBound + count, true)
    }

    mutating func note(_ new: any Error, in window: Range<Int>) throws {
        // Loading failed, and other sound does not help.
        if new is ModelFailure || new is NoWordTimes { throw new }
        switch TranscriptEvent.Failure(new) {
        case .modelMissing, .modelDamaged: throw new
        case .engine: break
        }
        if window.upperBound > longest?.upperBound ?? 0 { longest = window }
        last = window
        error = new
    }
}
