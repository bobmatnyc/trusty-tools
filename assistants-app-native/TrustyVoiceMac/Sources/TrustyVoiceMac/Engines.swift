import Foundation
import MeetingTester
import SpeechEngines
import VoiceMacCore

/// Why: one place says which engine is which adapter.
/// What: keeps one transcriber for each engine. A new engine is one more case.
/// Test: by hand on a Mac; `Rig` does the same with fakes.
@MainActor final class Engines {
    private let apple = AppleTranscriber()
    private let parakeet: ModelTranscriber
    private let whisper: any Transcriber

    init(log: any EventLog) {
        let models = URL.applicationSupportDirectory.appending(path: "io.trusty.voice.mac/Models", directoryHint: .isDirectory)
        parakeet = .parakeet(in: models, log: log, read: Self.read)
        whisper = ModelTranscriber.whisper(in: models, log: log, read: Self.read)
    }

    subscript(_ engine: EngineID) -> any Transcriber {
        switch engine {
        case .apple: apple
        case .parakeet: parakeet
        case .whisper: whisper
        }
    }

    /// The preview of a meeting is always Parakeet's, whatever engine the user chose. It never downloads the model.
    var live: PreviewEngine {
        PreviewEngine(isHere: { [parakeet] in
            switch await parakeet.model() {
            case .ready, .needsPreparing: true
            case .needsDownload, .unsupported: false
            }
        }, makeLoop: { [parakeet] in parakeet.parakeetLoop() })
    }

    /// The live sound as 16 kHz mono.
    private static let read: SoundReader = { sound, take in
        guard let sound = sound as? LiveSound else { return false }
        var resampler = SpeechResampler()
        do {
            for await piece in sound.pieces {
                guard take(try resampler.convert(piece.buffer)) else { return true }
            }
            _ = take(try resampler.flush())
            return true
        } catch {
            return false
        }
    }
}
