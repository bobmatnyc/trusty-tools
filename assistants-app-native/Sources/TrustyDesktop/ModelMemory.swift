import Dispatch

/// Why: a loaded model holds about 1 GB (#14631).
/// What: gives it back when macOS is short of memory, and after `idle` without a dictation while another app is
/// active, but never while any conversation records or recognizes. It comes back when the app becomes active or a
/// dictation starts.
/// Test: `ModelMemoryTests`.
@MainActor final class ModelMemory {
    static let idle: Duration = .seconds(30 * 60)

    private let model: any SpeechModel
    private let now: () -> ContinuousClock.Instant
    private var quietSince: ContinuousClock.Instant
    /// macOS asked for memory. Stays true until the last dictation has ended.
    var pressed = false
    private var source: (any DispatchSourceMemoryPressure)?

    init(_ model: any SpeechModel, now: @escaping () -> ContinuousClock.Instant = { .now }) {
        self.model = model
        self.now = now
        quietSince = now()
    }

    /// The app calls it every few seconds. `busy`: a conversation records or recognizes.
    /// `active`: the user can dictate at any moment, so only macOS takes the model away.
    func check(busy: Bool, active: Bool) {
        watch()
        // The time counts from the end of the last dictation, or from the moment the model is ready.
        if busy || model.state != .ready { quietSince = now() }
        guard model.state == .ready || model.state == .preparing else { pressed = false; return }
        guard !busy, pressed || (!active && quietSince.duration(to: now()) >= Self.idle) else { return }
        pressed = false
        model.release()
    }

    /// The app is active again.
    func prepare() {
        if model.state == .released { model.prepare() }
    }

    private func watch() {
        guard source == nil else { return }
        let source = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: .main)
        source.setEventHandler { [weak self] in MainActor.assumeIsolated { self?.pressed = true } }
        source.activate()
        self.source = source
    }
}
