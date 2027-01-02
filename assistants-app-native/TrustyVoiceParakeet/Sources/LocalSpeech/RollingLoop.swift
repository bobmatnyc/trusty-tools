import Foundation

/// Why: an engine gives one text for one sound, but the user reads while they speak.
/// What: the `RollingTranscriber` for any `TimedRecognizer`. One pass runs at a time, over the sound after the last fixed
/// word; the next one starts when it has ended, with all sound that came meanwhile. The sound lies in a file without a
/// name, so memory holds one window only. Core ML cannot be stopped: `cancel` answers at once, and a new recording waits
/// for the old pass. A failed pass is not the end, see `RollingRetry`. With a `ModelEngine` the first pass loads the model,
/// and it stays loaded until the recording ends; a recognizer must be loaded already. Without a model it gives `failed`.
/// Test: `RollingLoopTests`
@MainActor public final class RollingLoop: HoldableTranscriber {
    /// One recording. Its events are sent here only, so nothing follows the last one.
    @MainActor private final class Session {
        let events: AsyncStream<TranscriptEvent>.Continuation
        var reading: Task<Void, Never>?
        var work: Task<Void, Never>?
        var isOver = false
        /// The sound could not be written.
        var fault: (any Error)?

        init(_ events: AsyncStream<TranscriptEvent>.Continuation) { self.events = events }
    }

    private let ear: RollingEar
    private let started: TranscriptEvent
    private let rules: RollingRules
    private let makeSound: () throws -> RollingSound
    /// Whose model is used, when it is a shared one.
    private var model: ModelEngine?
    /// True while this loop keeps the model.
    private var isUsingModel = false
    /// A hold of this length gives the model back. In the background its memory could cost the app its life.
    var patience = Duration.seconds(10)
    private(set) var losingPatience: Task<Void, Never>?
    private var session: Session?
    /// Ends with the last pass, also after a `cancel`.
    private var computing: Task<Void, Never>?
    private let hold: RollingHold
    /// Goes up with each hold, so that a pass knows of one that is over again.
    private var holds = 0
    private var waiting: [CheckedContinuation<Void, Never>] = []
    /// A recording waits for the end of a hold. For a test.
    var isWaiting: Bool { !waiting.isEmpty }

    public var isHeld = false {
        didSet {
            guard isHeld != oldValue else { return }
            hold.isOn = isHeld
            if isHeld {
                holds += 1
                freeMemoryLater()
            } else {
                losingPatience?.cancel()
                if session != nil { takeModel() }
                wake()
            }
        }
    }

    public func freeMemory() {
        if isHeld { giveModelBack() }
    }

    private func freeMemoryLater() {
        losingPatience?.cancel()
        losingPatience = Task { [weak self, patience] in
            try? await Task.sleep(for: patience)
            if !Task.isCancelled { self?.freeMemory() }
        }
    }

    /// Loads nothing; the next pass does.
    private func takeModel() {
        guard !isUsingModel else { return }
        isUsingModel = true
        model?.beginUse()
    }

    /// The engine unloads it after a pass that still runs, and only if nobody else wants it.
    private func giveModelBack() {
        guard isUsingModel else { return }
        isUsingModel = false
        model?.endUse()
    }

    /// The names are for `started`. `windowLimit` is the longest sound of one pass in seconds, at least 5: 15 for
    /// Parakeet, 30 for Whisper.
    public convenience init(recognizer: any TimedRecognizer, engine: String, model: String, language: String, windowLimit: Double) {
        self.init(recognizer: recognizer, engine: engine, model: model, language: language, windowLimit: windowLimit) {
            try RollingSound()
        }
    }

    /// With the one model that the app has, also for dictation: a call waits until the other one has its answer. The model
    /// is loaded by the first pass. After the recording it is released, unless the app called `prepare` for itself.
    public convenience init(sharing model: ModelEngine, engine: String, model name: String, language: String, windowLimit: Double) {
        let hold = RollingHold()
        self.init(recognizer: EngineWords(model, hold), engine: engine, model: name, language: language, windowLimit: windowLimit,
                  hold: hold) { try RollingSound() }
        self.model = model
    }

    /// `makeSound` is for a test with a broken disk.
    init(recognizer: any TimedRecognizer, engine: String, model: String, language: String, windowLimit: Double,
         hold: RollingHold = RollingHold(), makeSound: @escaping () throws -> RollingSound) {
        self.hold = hold
        self.makeSound = makeSound
        ear = RollingEar(recognizer: recognizer)
        started = .started(engine: engine, model: model, language: language)
        rules = RollingRules(windowLimit: max(windowLimit, 5))
    }

    public func start(_ audio: AsyncStream<[Float]>) -> AsyncStream<TranscriptEvent> {
        // Before the old recording ends, or its model would be released and loaded again.
        model?.beginUse()
        defer { model?.endUse() }
        cancel()
        takeModel()
        if isHeld { freeMemoryLater() }
        let (stream, events) = AsyncStream.makeStream(of: TranscriptEvent.self)
        let new = Session(events)
        session = new
        events.yield(started)
        events.onTermination = { [weak self, weak new] reason in
            guard case .cancelled = reason else { return }
            Task { @MainActor [weak self, weak new] in
                guard let self, let new, self.session === new else { return }
                self.cancel()
            }
        }
        do {
            let sound = try makeSound()
            new.reading = Task.detached(priority: .userInitiated) { [weak self, weak new] in
                await sound.take(audio) { [weak self, weak new] error in await self?.lostSound(error, in: new) }
            }
            new.work = Task { await run(new, sound) }
        } catch {
            // Only a cancelled reader ends the stream of the app. Without one it would collect the sound for ever.
            let reader: Task<Void, Never> = Task.detached { for await _ in audio {} }
            reader.cancel()
            end(new, .failed(TranscriptEvent.Failure(error)))
        }
        return stream
    }

    /// The stream still gives what it holds, then it ends.
    public func stop() { session?.reading?.cancel() }

    public func cancel() {
        guard let session else { return }
        end(session, .cancelled)
        session.reading?.cancel()
        session.work?.cancel()
        // It may wait for the end of a hold.
        wake()
    }

    private func wake() {
        let waiting = self.waiting
        self.waiting = []
        waiting.forEach { $0.resume() }
    }

    /// A hold does not keep this back.
    private func lostSound(_ error: any Error, in session: Session?) {
        session?.fault = error
        wake()
    }

    private func untilLetGo(_ session: Session) async throws {
        while isHeld {
            if let fault = session.fault { throw fault }
            try Task.checkCancellation()
            await withCheckedContinuation { waiting.append($0) }
        }
        try Task.checkCancellation()
    }

    private func send(_ event: TranscriptEvent, in session: Session) {
        guard !session.isOver else { return }
        session.events.yield(event)
    }

    private func end(_ old: Session, _ event: TranscriptEvent) {
        guard !old.isOver else { return }
        send(event, in: old)
        old.isOver = true
        old.events.finish()
        giveModelBack()
        if session === old { session = nil }
    }

    // MARK: Passes

    private func run(_ session: Session, _ sound: RollingSound) async {
        do {
            let live = try await listen(session, sound)
            end(session, .final(try await finalGroups(live, session, sound)))
        } catch {
            // After a `cancel` the session is over, and this says nothing. A failed final pass is said too: groups without
            // text would hide it, and the live text is complete anyway.
            end(session, .failed(TranscriptEvent.Failure(error)))
            session.reading?.cancel()
        }
    }

    /// The live part, to the last word.
    private func listen(_ session: Session, _ sound: RollingSound) async throws -> [LiveSegment] {
        var words = RollingWords(rules), segments = RollingSegments(rules), live: [LiveSegment] = []
        var retry = RollingRetry(), heard = 0, shown = "", isLast = false
        do {
            while !isLast {
                _ = try await sound.wait(for: heard + Int(rules.step * Double(RollingRules.rate)))
                try await untilLetGo(session)
                // With all sound that came during a hold.
                let now = try await sound.wait(for: 0)
                let fixed: [RollingWord]
                if now.isEnded, now.count == heard, !retry.isFailing {
                    isLast = true
                    fixed = words.finish()
                } else {
                    let window = try retry.window(self.window(from: words.start, in: now.count))
                    heard = window.samples.upperBound
                    // The user keeps the text of the pass before.
                    guard let new = try await pass(window.samples, of: sound, &retry, session) else { continue }
                    isLast = now.isEnded && heard == now.count
                    fixed = words.take(new, upTo: seconds(heard), isLast: isLast, isShortened: window.isShortened)
                }
                let closed = segments.add(fixed, next: isLast ? nil : words.tail.first?.start ?? seconds(heard))
                live += closed
                let provisional = (segments.unclosed + words.tail).text
                guard !closed.isEmpty || provisional != shown else { continue }
                shown = provisional
                send(.update(confirmed: closed.map(\.segment), provisional: provisional), in: session)
            }
        } catch {
            // The words that the user sees stay, before `failed` says that something is missing.
            let rest = segments.add(words.finish(), next: nil)
            if !rest.isEmpty { send(.update(confirmed: rest.map(\.segment), provisional: ""), in: session) }
            throw error
        }
        return live
    }

    /// One more look at the whole recording, always with full windows: each word has all the sound around it.
    private func finalGroups(_ live: [LiveSegment], _ session: Session, _ sound: RollingSound) async throws -> [FinalGroup] {
        let count = await sound.count
        var words = RollingWords(rules), retry = RollingRetry(), found: [RollingWord] = [], isLast = count == 0
        while !isLast {
            let window = try retry.window(self.window(from: words.start, in: count))
            guard let new = try await pass(window.samples, of: sound, &retry, session) else { continue }
            isLast = window.samples.upperBound == count
            found += words.take(new, upTo: seconds(window.samples.upperBound), isLast: isLast, isShortened: window.isShortened)
        }
        guard live.isEmpty, !found.isEmpty else { return FinalGroup.groups(of: live, final: found) }
        // Only this pass heard something. Its words need a segment, or the app has nothing to put them in.
        var segments = RollingSegments(rules)
        let late = segments.add(found, next: nil)
        send(.update(confirmed: late.map(\.segment), provisional: ""), in: session)
        return FinalGroup.groups(of: late, final: found)
    }

    private func window(from start: Double, in count: Int) -> Range<Int> {
        let first = min(max(Int(start * Double(RollingRules.rate)), 0), count)
        return first..<min(first + Int(rules.windowLimit * Double(RollingRules.rate)), count)
    }

    private func seconds(_ samples: Int) -> Double { Double(samples) / Double(RollingRules.rate) }

    /// Nil when it failed and another window may work.
    private func pass(_ window: Range<Int>, of sound: RollingSound, _ retry: inout RollingRetry,
                      _ session: Session) async throws -> [RollingWord]? {
        while true {
            // First the pass before it, which may be one of a cancelled recording: a hold can begin meanwhile.
            await computing?.value
            try await untilLetGo(session)
            let before = holds
            do {
                let words = try await self.words(in: window, of: sound)
                retry = RollingRetry()
                return words
            } catch {
                try Task.checkCancellation()
                // It did not start, or the system stopped the engine in the background. That says nothing about the sound.
                if holds != before { continue }
                try retry.note(error, in: window)
                return nil
            }
        }
    }

    private func words(in window: Range<Int>, of sound: RollingSound) async throws -> [RollingWord] {
        let start = seconds(window.lowerBound)
        let work: Task<[RollingWord], any Error> = Task.detached(priority: .userInitiated) { [ear, hold] in
            let samples = try await sound.samples(window)
            try Task.checkCancellation()
            guard await !hold.isOn else { throw Held() }
            return try await ear.words(of: samples, from: start)
        }
        computing = Task { _ = await work.result }
        let result = await withTaskCancellationHandler { await work.result } onCancel: { work.cancel() }
        try Task.checkCancellation()
        return try result.get()
    }
}

extension TranscriptEvent.Failure {
    init(_ error: any Error) {
        self = switch error {
        case let known as TranscriptEvent.Failure: known
        case ModelProblem.missing, TranscriptionError.notReady: .modelMissing
        case ModelProblem.damaged: .modelDamaged
        default: .engine(code: (error as NSError).code)
        }
    }
}
