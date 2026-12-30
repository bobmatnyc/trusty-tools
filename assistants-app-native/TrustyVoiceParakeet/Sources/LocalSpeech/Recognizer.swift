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

    public init(_ text: String, isUncertain: Bool = false, mayMissWords: Bool = false) {
        self.text = text
        self.isUncertain = isUncertain
        self.mayMissWords = mayMissWords
    }
}
