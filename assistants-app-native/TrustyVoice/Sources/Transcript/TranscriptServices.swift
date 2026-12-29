import Foundation

/// Whether words can be made on this device, in the app's language.
enum WordAvailability: Equatable, Sendable {
    case ready
    /// Apple's speech files for the language are not on the device. Nothing downloads them without a tap.
    case needsDownload
    /// iOS is downloading them, for this or another app.
    case downloading
    /// The reason, for the screen.
    case unavailable(String)
}

/// Why: Apple's transcriber needs iOS 26, some hardware and speech files, and tests need none of them.
/// What: timed words from one sound file, on the device only. `words` never downloads anything. Times count from
/// the start of the file. It ends soon after its task is cancelled. `progress` is a part of 1.
/// Test: `TranscriptModelTests` use a fake.
protocol WordSource: Sendable {
    func availability() async -> WordAvailability
    /// Downloads Apple's speech files. Call it only for a tap that asks for exactly this.
    func download() async throws
    func words(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [TimedWord]
}

/// Why: the engine for speakers needs iOS 26, as the words do, and large models; tests need neither.
/// What: who speaks when, for one file with the whole meeting: each call names the voices anew. No speech is an
/// empty list, not an error. The rules for times, cancelling and progress are those of `WordSource`.
/// Test: `TranscriptModelTests` use a fake.
protocol SpeakerSource: Sendable {
    func segments(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [SpeakerSegment]
}

/// For a system without Apple's transcriber.
struct NoWordSource: WordSource {
    static let reason = "A transcript needs iOS 26 or later. Recording and playing work without it."
    func availability() async -> WordAvailability { .unavailable(Self.reason) }
    func download() async throws { throw TranscriptError.unavailable(Self.reason) }
    func words(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [TimedWord] {
        throw TranscriptError.unavailable(Self.reason)
    }
}

enum TranscriptError: LocalizedError, Equatable {
    case unavailable(String), notInstalled, noSound, tooLong, locked, speakerModels

    var errorDescription: String? {
        switch self {
        case .unavailable(let reason): reason
        case .notInstalled: "Apple's speech files for this language are not on this device."
        case .noSound: "No file of this recording could be read."
        case .tooLong: "This recording is too long for a transcript."
        case .locked: "The recording cannot be read now. Unlock the device and try again."
        case .speakerModels: "The speaker model in this app is missing, damaged or not usable on this device. An update of the app can repair it."
        }
    }
}
