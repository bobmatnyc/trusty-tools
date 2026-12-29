/// Why: the user compares speech engines on the same Mac.
/// What: the engines they can choose. A new one needs a case here, an adapter behind `Transcriber`, and
/// for an engine with its own model files a `ModelManifest` and a `Recognizer`.
/// Test: `EngineTests`
public enum EngineID: String, CaseIterable, Sendable {
    case apple, parakeet, whisper

    public var name: String {
        switch self {
        case .apple: "Apple"
        case .parakeet: "Parakeet"
        case .whisper: "Whisper"
        }
    }
}

/// What an engine needs before it can use sound.
public enum SpeechModel: Equatable, Sendable {
    case ready
    /// The files are on this Mac but not loaded yet.
    case needsPreparing
    /// `bytes` is nil when macOS does not tell the size.
    case needsDownload(bytes: Int64?)
    case unsupported
}

/// A download that runs. Dictation with another engine goes on meanwhile.
public struct ModelDownload: Equatable, Sendable {
    public let engine: EngineID
    public internal(set) var fraction: Double
}

public struct EngineProblem: Equatable, Sendable {
    public enum Kind: Equatable, Sendable { case downloadFailed, damaged, prepareFailed, removeFailed, wrongFileList }
    public let engine: EngineID
    public let kind: Kind
}
