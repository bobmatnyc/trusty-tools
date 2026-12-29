import Foundation
import LocalSpeech
import TrustyVoiceParakeet
import VoiceMacCore

/// Why: the app and engine-check must use the same model, files and limits.
/// What: the engines with files of their own, each in its folder inside `models`.
/// Test: scripts/remote-model-test.sh
extension ModelTranscriber {
    public static func parakeet(in models: URL, log: any EventLog, read: @escaping SoundReader) -> ModelTranscriber {
        ModelTranscriber(store: .parakeet(in: models.appending(path: "Parakeet", directoryHint: .isDirectory)),
                         recognizer: ParakeetRecognizer(.current), log: log, read: read)
    }
}
