import Foundation

/// The library with the model. It must read only the folder it gets, and never the network.
public protocol Recognizer: Sendable {
    /// Shorter sound is filled up with silence.
    var minimumSamples: Int { get }
    /// Returns when `text` works. The first time, Core ML prepares the model for this Mac.
    func load(from folder: URL) async throws
    func unload() async
    func text(of samples: [Float]) async throws -> String
    /// The text with its doubts; `text` without any for a library that tells none.
    func recognition(of samples: [Float]) async throws -> Recognition
}

extension Recognizer {
    public func recognition(of samples: [Float]) async throws -> Recognition { Recognition(try await text(of: samples)) }
}

/// Recognized text, and whether the user must look at it before it goes anywhere. Parakeet tells no doubts; the two
/// flags are here because Whisper, in Trusty Voice for the Mac, runs behind the same protocol.
public struct Recognition: Equatable, Sendable {
    public let text: String
    public let isUncertain: Bool
    /// The recognition may have lost a word of an uncertain text.
    public let mayMissWords: Bool
    /// Each reason of the two flags, for a log. Nothing is decided by it.
    public let doubts: Set<Doubt>
    /// For a log. Only the rule for quiet speech reads them, before this value is made.
    public let numbers: RecognitionNumbers

    public init(_ text: String, isUncertain: Bool = false, mayMissWords: Bool = false, doubts: Set<Doubt> = [],
                numbers: RecognitionNumbers = RecognitionNumbers()) {
        self.text = text
        self.isUncertain = isUncertain
        self.mayMissWords = mayMissWords
        self.doubts = doubts
        self.numbers = numbers
    }
}

/// The rule that made a text uncertain. Names only, so that a log can have them.
public enum Doubt: CaseIterable, Sendable {
    /// A long stretch without a pause.
    case noPause
    /// Nothing in the whole recording is as loud as speech.
    case quietRecording
    /// One part of the text is where the sound is quiet.
    case quietPart
    /// The same, but the model gave the part no end, so only its start was looked at.
    case quietPartWithoutEnd
    /// The model gave a part a time that makes no sense.
    case partWithoutPlace
    case roundBrackets
}
