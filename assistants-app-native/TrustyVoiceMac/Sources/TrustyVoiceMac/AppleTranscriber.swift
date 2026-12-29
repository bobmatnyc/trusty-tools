import AVFAudio
import Speech
import VoiceMacCore

/// Why: Apple's `SpeechTranscriber` of macOS 26 runs on the Mac only and needs no package.
/// What: feeds the sound to one `SpeechAnalyzer` for each recording and joins its final results.
/// macOS keeps the model; the app asks for its download only after the user's click.
/// Test: physical, check 1 of the checks page; `FakeTranscriber` stands in for it in tests.
@MainActor final class AppleTranscriber: Transcriber {
    enum Failure: Error { case unsupported, format, sound }

    private var analyzer: SpeechAnalyzer?
    private var feeder: Task<Bool, Never>?
    private var reader: Task<Transcript, Never>?
    private var isEnding = false
    /// Changes with each begin and cancel; a `begin` that was overtaken ends itself.
    private var session = 0

    private func module() async -> SpeechTranscriber? {
        guard SpeechTranscriber.isAvailable,
              let locale = await SpeechTranscriber.supportedLocale(equivalentTo: .current) else { return nil }
        return SpeechTranscriber(locale: locale, preset: .transcription)
    }

    func model() async -> SpeechModel {
        guard let module = await module() else { return .unsupported }
        switch await AssetInventory.status(forModules: [module]) {
        case .installed: return .ready
        case .unsupported: return .unsupported
        default: return .needsDownload(bytes: nil)
        }
    }

    func download(_ progress: @escaping @MainActor (Double) -> Void) async throws {
        guard let module = await module() else { throw Failure.unsupported }
        // Nil means that nothing is missing any more.
        guard let request = try await AssetInventory.assetInstallationRequest(supporting: [module]) else { return }
        let reports = Task {
            while !Task.isCancelled {
                progress(request.progress.fractionCompleted)
                try? await Task.sleep(for: .milliseconds(300))
            }
        }
        defer { reports.cancel() }
        let running = request.progress
        try await withTaskCancellationHandler {
            try await request.downloadAndInstall()
        } onCancel: {
            running.cancel()
        }
    }

    func begin(_ sound: any Sound, broke: @escaping @MainActor () -> Void) async throws {
        session += 1
        let mine = session
        guard let sound = sound as? LiveSound, let module = await module() else { throw Failure.unsupported }
        guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [module]),
              let middle = AVAudioFormat(standardFormatWithSampleRate: format.sampleRate, channels: 1),
              format.channelCount == 1, [.pcmFormatInt16, .pcmFormatFloat32].contains(format.commonFormat) else {
            throw Failure.format
        }
        guard session == mine else { throw CancellationError() }
        let analyzer = SpeechAnalyzer(modules: [module],
                                      options: .init(priority: .userInitiated, modelRetention: .lingering))
        let (inputs, output) = AsyncStream.makeStream(of: AnalyzerInput.self)
        self.analyzer = analyzer
        isEnding = false
        feeder = Task.detached(priority: .userInitiated) {
            defer { output.finish() }
            var resampler = SpeechResampler(to: middle)
            do {
                for await piece in sound.pieces {
                    if let input = try Self.input(resampler.convert(piece.buffer), format) { output.yield(input) }
                }
                if let input = try Self.input(resampler.flush(), format) { output.yield(input) }
                return true
            } catch {
                await broke()
                return false
            }
        }
        reader = Task { [weak self] in
            var text = "", isComplete = true
            do {
                for try await result in module.results { text += String(result.text.characters) }
            } catch {
                isComplete = false
            }
            if self?.isEnding == false { broke() }
            return Transcript(text: text, isComplete: isComplete)
        }
        try await analyzer.start(inputSequence: inputs)
        guard session == mine else {
            await analyzer.cancelAndFinishNow()
            throw CancellationError()
        }
    }

    func finish() async -> Transcript {
        isEnding = true
        guard let analyzer, let feeder, let reader else { return Transcript(text: "", isComplete: false) }
        let isFed = await feeder.value
        var isFinished = true
        do {
            try await analyzer.finalizeAndFinishThroughEndOfInput()
        } catch {
            isFinished = false
            await analyzer.cancelAndFinishNow()
        }
        let heard = await reader.value
        if self.analyzer === analyzer { self.analyzer = nil }
        return Transcript(text: heard.text, isComplete: heard.isComplete && isFed && isFinished)
    }

    @discardableResult func cancel() -> Task<Void, Never> {
        isEnding = true
        feeder?.cancel()
        reader?.cancel()
        session += 1
        let analyzer = analyzer
        self.analyzer = nil
        return Task { await analyzer?.cancelAndFinishNow() }
    }

    /// Samples in the format the analyzer asks for.
    private nonisolated static func input(_ samples: [Float], _ format: AVAudioFormat) throws -> AnalyzerInput? {
        guard !samples.isEmpty else { return nil }
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)) else {
            throw Failure.sound
        }
        buffer.frameLength = AVAudioFrameCount(samples.count)
        if let target = buffer.int16ChannelData?[0] {
            for (index, sample) in samples.enumerated() { target[index] = Int16(min(max(sample, -1), 1) * 32_767) }
        } else if let target = buffer.floatChannelData?[0] {
            for (index, sample) in samples.enumerated() { target[index] = sample }
        } else {
            throw Failure.sound
        }
        return AnalyzerInput(buffer: buffer)
    }
}
