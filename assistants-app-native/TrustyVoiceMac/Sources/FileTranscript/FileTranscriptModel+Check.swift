import Foundation

/// A word with known times, for the check tool.
public struct GivenWord: Sendable {
    let text: String, start: Double, end: Double
    public init(text: String, start: Double, end: Double) {
        self.text = text
        self.start = start
        self.end = end
    }
}

/// Why: the check tool must run the code of the app, but it has no bundle with models, and it can measure the
/// speakers without Apple's recognition.
/// Test: scripts/remote-speaker-test.sh
extension FileTranscriptModel {
    /// `given`: these words instead of Apple's.
    public convenience init(checkIn directory: URL, models: URL, checksums: URL, locale: Locale, given: [GivenWord]?) {
        let words: any WordSource = given.map { GivenWordSource(words: $0) } ?? AppleWordSource(locale: locale)
        self.init(sound: SoundCopy(directory: directory), words: words,
                  speakers: FluidSpeakerSource(models: SpeakerModels(directory: models, checksums: checksums)),
                  copyText: { _, _ in })
    }
}

private struct GivenWordSource: WordSource {
    let words: [GivenWord]
    func availability() async -> WordAvailability { .ready }
    func download() async throws {}
    func words(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [TimedWord] {
        words.map { TimedWord(text: " " + $0.text, start: $0.start, end: $0.end) }
    }
}
