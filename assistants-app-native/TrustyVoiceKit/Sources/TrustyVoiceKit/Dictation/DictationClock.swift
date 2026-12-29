/// Why: tests of time limits must not sleep.
/// What: a monotonic time since any fixed moment, and a cancellable sleep.
/// Test: `ManualClock` stands in for it in `DictationTests`.
protocol DictationClock: Sendable {
    var now: Duration { get }
    func sleep(for duration: Duration) async throws
}

/// The device's clock. It runs on while the device sleeps.
struct SystemDictationClock: DictationClock {
    private let start = ContinuousClock.now
    var now: Duration { start.duration(to: .now) }
    func sleep(for duration: Duration) async throws { try await Task.sleep(for: duration) }
}
