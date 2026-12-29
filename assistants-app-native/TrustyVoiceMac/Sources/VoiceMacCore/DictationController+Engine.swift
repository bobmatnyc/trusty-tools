import Foundation
import LocalSpeech

/// Why: the user chooses the engine and decides about each download.
/// What: the chosen engine, its model and what the pane says about both. Nothing here changes the engine
/// by itself, and only `downloadModel` downloads. A download does not stop a dictation.
/// Test: `EngineTests`
extension DictationController {
    var transcriber: any Transcriber { ports.transcriber(engine) }

    public var canChooseEngine: Bool {
        switch phase {
        case .idle, .notice, .held: true
        case .starting, .preparing, .recording, .transcribing, .inserting: false
        }
    }

    /// A dictation or the conversation needs Apple's recognition now, so other work with it must wait.
    public var usesAppleSpeech: Bool {
        if desk.holder == .conversation { return true }
        guard engine == .apple else { return false }
        return switch phase {
        case .starting, .preparing, .recording, .transcribing: true
        case .idle, .inserting, .notice, .held: false
        }
    }

    /// Why the engine cannot change now, in place of a control that only looks switched off.
    public var engineLockLine: String? {
        canChooseEngine ? nil : "You can change the engine when this dictation has ended. It uses \(engine.name)."
    }

    public func chooseEngine(_ next: EngineID) {
        guard canChooseEngine, next != engine else { return }
        transcriber.unload()
        engine = next
        ports.store.engine = next
        model = nil
        engineProblem = nil
        isPreparing = false
        // The notice was about the other engine.
        if case .notice = phase { phase = .idle }
        isPaneOpen = true
        refreshEngine()
    }

    /// Looks at the model and loads it, so that the first dictation need not wait.
    func refreshEngine() {
        engineWork = Task { [weak self] in await self?.updateEngine() }
    }

    private func updateEngine() async {
        let id = engine
        let found = await transcriber.model()
        guard engine == id else { return }
        model = found
        var isReady = found == .ready
        if found == .needsPreparing { isReady = await prepareEngine() }
        if isReady, phase == .notice(.notReady) { phase = .notice(.modelReady) }
    }

    /// True when the chosen engine can use sound now.
    func prepareEngine() async -> Bool {
        let id = engine, transcriber = transcriber
        engineProblem = nil
        isPreparing = true
        var problem: EngineProblem.Kind?
        do {
            try await transcriber.prepare()
        } catch {
            guard engine == id else { return false }
            ports.log.note(.prepareFailed(code: (error as NSError).code))
            problem = switch error {
            case ModelProblem.damaged: .damaged
            case is EngineWithoutFiles.Failure: .wrongFileList
            default: .prepareFailed
            }
        }
        let found = await transcriber.model()
        guard engine == id else { return false }
        isPreparing = false
        model = found
        if let problem { report(problem, id) }
        return found == .ready
    }

    private func report(_ kind: EngineProblem.Kind, _ id: EngineID) {
        engineProblem = EngineProblem(engine: id, kind: kind)
        isPaneOpen = true
    }

    // MARK: Download and removal, each only after a click

    public func downloadModel() {
        guard download == nil, case .needsDownload = model else { return }
        let id = engine, transcriber = transcriber
        downloadRun += 1
        let run = downloadRun
        engineProblem = nil
        download = ModelDownload(engine: id, fraction: 0)
        downloadWork = Task { [weak self] in
            var problem: EngineProblem.Kind?
            do {
                try await transcriber.download { self?.show($0, run) }
            } catch {
                self?.ports.log.note(.downloadFailed(code: (error as NSError).code))
                problem = if case ModelProblem.damaged = error { .damaged } else { .downloadFailed }
            }
            guard let self, downloadRun == run else { return }
            download = nil
            if engine == id { await updateEngine() }
            if let problem { report(problem, id) }
        }
    }

    /// In steps of a percent, so that the pane is not drawn for each packet.
    private func show(_ fraction: Double, _ run: Int) {
        guard run == downloadRun, let old = download?.fraction, fraction >= old + 0.01 || fraction == 1 else { return }
        download?.fraction = fraction
    }

    public func cancelDownload() {
        guard download != nil else { return }
        downloadRun += 1
        downloadWork?.cancel()
        download = nil
        refreshEngine()
    }

    /// What a removal frees; nil when there is nothing to remove now.
    public var removableBytes: Int64? {
        guard canChooseEngine, !isPreparing, download?.engine != engine, model == .ready || model == .needsPreparing else {
            return nil
        }
        return transcriber.removableBytes
    }

    public func removeModel() {
        guard removableBytes != nil else { return }
        let id = engine, transcriber = transcriber
        // From here on no recording can start with it.
        transcriber.unload()
        model = nil
        engineProblem = nil
        engineWork = Task { [weak self] in
            var hasFailed = false
            do {
                try await transcriber.remove()
            } catch {
                hasFailed = true
                self?.ports.log.note(.removeFailed(code: (error as NSError).code))
            }
            await self?.updateEngine()
            if hasFailed { self?.report(.removeFailed, id) }
        }
    }
}
