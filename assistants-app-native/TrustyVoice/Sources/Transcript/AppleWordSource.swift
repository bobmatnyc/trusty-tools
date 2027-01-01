import AVFAudio
import CoreMedia
import Foundation
import Speech

enum WordSources {
    /// What this system offers for the language in which the app listens.
    static func current(locale: Locale) -> any WordSource {
        if #available(iOS 26, *) { AppleWordSource(locale: locale) } else { NoWordSource() }
    }
}

/// Why: Apple's `SpeechTranscriber` runs on the device only; it has no server mode that could be switched on.
/// What: the words of one file with their times. Only `download` asks iOS for speech files.
/// Test: `wordsKeepTextWithoutATime` for the times; the rest needs a real device.
@available(iOS 26, *)
struct AppleWordSource: WordSource {
    let locale: Locale

    func availability() async -> WordAvailability {
        guard SpeechTranscriber.isAvailable else {
            return .unavailable("This device cannot make transcripts. Recording and playing work without them.")
        }
        guard let module = await module() else {
            return .unavailable("Apple's transcription on the device does not support this language: \(SpeechLanguage.name(of: locale)).")
        }
        switch await AssetInventory.status(forModules: [module]) {
        case .installed: return .ready
        case .downloading: return .downloading
        case .supported: return .needsDownload
        case .unsupported: return .unavailable("Transcripts are not possible on this device in this language.")
        @unknown default: return .unavailable("Transcripts are not possible on this device now.")
        }
    }

    func download() async throws {
        guard let module = await module() else { return }
        // Nil when everything is there already.
        guard let request = try await AssetInventory.assetInstallationRequest(supporting: [module]) else { return }
        #if os(macOS)
        // Cancel in the Mac app stops it; the iPhone app has no such button.
        let running = request.progress
        try await withTaskCancellationHandler { try await request.downloadAndInstall() } onCancel: { running.cancel() }
        #else
        try await request.downloadAndInstall()
        #endif
    }

    func words(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [TimedWord] {
        switch await availability() {
        case .ready: break
        case .needsDownload, .downloading: throw TranscriptError.notInstalled
        case .unavailable(let reason): throw TranscriptError.unavailable(reason)
        }
        guard let module = await module(), let language = module.selectedLocales.first else { throw TranscriptError.notInstalled }
        // Another app may have installed the files. They are on the device, so this only claims them.
        try await AssetInventory.reserve(locale: language)
        let sound = try AVAudioFile(forReading: file)
        let seconds = Double(sound.length) / sound.processingFormat.sampleRate
        let analyzer = SpeechAnalyzer(modules: [module])
        return try await withTaskCancellationHandler {
            async let words = Self.collect(module, seconds: seconds, progress: progress)
            do {
                if let end = try await analyzer.analyzeSequence(from: sound) {
                    try await analyzer.finalizeAndFinish(through: end)
                } else {
                    await analyzer.cancelAndFinishNow()
                }
            } catch {
                // Without this the results never end, and `words` is awaited when this scope is left.
                await analyzer.cancelAndFinishNow()
                throw error
            }
            let all = try await words
            // A cancelled analysis can end like a complete one.
            try Task.checkCancellation()
            return all
        } onCancel: {
            Task { await analyzer.cancelAndFinishNow() }
        }
    }

    private static func collect(_ module: SpeechTranscriber, seconds: Double,
                                progress: @Sendable (Double) -> Void) async throws -> [TimedWord] {
        var pieces: [TimedPiece] = []
        // Without `volatileResults` each result is final and comes once.
        for try await result in module.results {
            for (range, span) in result.text.runs[AttributeScopes.SpeechAttributes.TimeRangeAttribute.self] {
                pieces.append(TimedPiece(text: String(result.text[span].characters),
                                         start: range?.start.seconds, end: range?.end.seconds))
            }
            if seconds > 0 { progress(min(1, result.range.end.seconds / seconds)) }
        }
        return TimedPiece.words(from: pieces)
    }

    /// Nil when Apple does not support the language.
    private func module() async -> SpeechTranscriber? {
        guard let supported = await SpeechTranscriber.supportedLocale(equivalentTo: locale) else { return nil }
        return SpeechTranscriber(locale: supported, transcriptionOptions: [], reportingOptions: [],
                                 attributeOptions: [.audioTimeRange])
    }
}

/// Text as the transcriber gives it. Spaces and punctuation can come without a time.
struct TimedPiece {
    let text: String
    let start: Double?
    let end: Double?

    /// Adds text without a time to the word before it, or to the first word. When no piece has a time, all text
    /// is one word at 0, which gets no speaker.
    /// Test: `wordsKeepTextWithoutATime`, `textWithoutAnyTimeIsKeptWithoutASpeaker`
    static func words(from pieces: [TimedPiece]) -> [TimedWord] {
        var words: [TimedWord] = []
        var lead = ""
        for piece in pieces {
            if let start = piece.start, let end = piece.end, start.isFinite, end.isFinite {
                words.append(TimedWord(text: lead + piece.text, start: start, end: end))
                lead = ""
            } else if words.isEmpty {
                lead += piece.text
            } else {
                words[words.count - 1].text += piece.text
            }
        }
        if words.isEmpty, !lead.allSatisfy(\.isWhitespace) { return [TimedWord(text: lead, start: 0, end: 0)] }
        return words
    }
}
