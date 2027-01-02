import Foundation
import LocalSpeech
import TrustyVoiceParakeet
import VoiceMacCore

/// Why: the app and engine-check must use the same model, files and limits.
/// What: the engines with files of their own, each in its folder inside `models`.
/// Test: scripts/remote-model-test.sh
extension ModelTranscriber {
    public static func parakeet(in models: URL, log: any EventLog, read: @escaping SoundReader) -> ModelTranscriber {
        ModelTranscriber(store: .parakeet(in: models), recognizer: ParakeetRecognizer(.current), log: log, read: read)
    }

    /// Text during a meeting, with the model of this transcriber. Only for the one from `parakeet`.
    public func parakeetLoop() -> any RollingTranscriber { RollingLoop.parakeet(sharing: engine) }

    /// Writes the language of `locale`, and never translates.
    public static func whisper(in models: URL, locale: Locale = .current, log: any EventLog,
                               heard: (@Sendable ([Int], [SpokenPart]) -> Void)? = nil,
                               read: @escaping SoundReader) -> any Transcriber {
        let language = WhisperModel.language(of: locale)
        return engine(with: WhisperModel.manifest, in: models.appending(path: "Whisper", directoryHint: .isDirectory),
                      recognizer: WhisperRecognizer(language: language, heard: heard), log: log,
                      knowsLanguage: language != nil, read: read)
    }
}
