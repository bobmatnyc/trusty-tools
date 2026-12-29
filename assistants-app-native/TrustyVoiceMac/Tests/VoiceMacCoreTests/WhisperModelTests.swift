import Foundation
import LocalSpeech
import Testing
@testable import VoiceMacCore

struct WhisperModelTests {
    @Test func theWhisperManifestIsComplete() throws {
        let manifest = try #require(WhisperModel.manifest)
        #expect(manifest.bytes == 629_481_698)
        #expect(Set(manifest.files.map(\.path)).count == 19)
        #expect(manifest.files.allSatisfy { $0.sha256.count == 64 && !$0.path.contains("..") })
        #expect(manifest.files.allSatisfy { ModelManifest.allows(manifest.url(of: $0)) })
        // WhisperKit would fetch a missing tokenizer itself, so it must be one of the checked files.
        let tokenizer = manifest.files.filter { $0.path.hasPrefix("tokenizer/") }.map { manifest.url(of: $0).absoluteString }
        let source = "https://huggingface.co/openai/whisper-large-v3/resolve/06f233fe06e710322aca913c1bc4249a0d71fce1/"
        #expect(tokenizer == [source + "tokenizer.json", source + "tokenizer_config.json"])
        #expect(SpeechModel.needsDownload(bytes: manifest.bytes).offer(for: .whisper)?.button == "Download 629 MB")
    }

    @Test func whisperGetsTheLanguageOfTheMac() {
        #expect(WhisperModel.languages.count == 100)
        for (locale, code) in [("en_US", "en"), ("de_CH", "de"), ("nb_NO", "no"), ("fil_PH", "tl"), ("zh-Hant_TW", "zh"),
                               ("ga_IE", nil)] {
            #expect(WhisperModel.language(of: Locale(identifier: locale)) == code)
        }
    }

    @Test func theWhisperCreditsNameTheFilesInUse() throws {
        let package = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let credits = try String(contentsOf: package.appending(path: "Licenses/Whisper-CREDITS.txt"), encoding: .utf8)
        let manifest = try #require(WhisperModel.manifest)
        for file in manifest.files {
            // /<owner>/<name>/resolve/<revision>/
            let parts = manifest.url(of: file).pathComponents
            #expect(credits.contains("\(parts[1])/\(parts[2])") && credits.contains(parts[4]))
        }
        #expect(credits.contains("Copyright (c) 2022 OpenAI"))
    }
}
