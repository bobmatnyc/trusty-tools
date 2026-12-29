import Foundation
import Observation

/// What the app shows about the model. It changes only on the main actor.
public enum ModelState: Equatable, Sendable {
    /// Before the first `refresh`.
    case unknown
    /// With the size of the download.
    case notDownloaded(bytes: Int64)
    /// 0...1, in steps of one percent.
    case downloading(Double)
    /// A file was not the expected one. The files are deleted; `download` again.
    case damaged(bytes: Int64)
    /// On this device, not in memory.
    case downloaded
    /// Checks all files and loads them. The first time in each app can take minutes.
    case preparing
    /// `transcribe` works.
    case ready
    /// The same call may be made again.
    case failed(ModelFailure)
}

/// Why: the app keeps this protocol, so that its tests need no model.
/// What: one model on this device. Nothing here starts by itself, and only `download` uses the network. The calls return
/// to the main actor, but no work is done there.
/// Test: `ModelEngineTests`; `FakeSpeechEngine` stands in for it.
@MainActor public protocol SpeechEngine: AnyObject, Observable {
    var state: ModelState { get }

    /// Looks at the files, and takes the place of an old `failed` or `damaged`. Loads and downloads nothing.
    func refresh() async

    /// Only after the user's click or tap. Returns at the end. Does nothing while a download runs or when the model is there.
    /// Throws a `ModelFailure`, `ModelProblem.damaged` or a `CancellationError`; `state` says the same. During a `remove`
    /// it throws `ModelProblem.missing`.
    func download() async throws
    /// The state is `notDownloaded` at once, and the partial files are deleted.
    func cancelDownload()

    /// Loads the model. A second call waits for the first one. Throws like `download`, and `ModelProblem.missing` when the
    /// files are not there, and during a `download` or a `remove`.
    /// It cannot be stopped; `release` makes it end without a loaded model.
    func prepare() async throws
    /// Gives the memory back, also when a `prepare` ends later, and after a transcription that still computes.
    func release()
    /// Releases, then deletes the files.
    func remove() async throws

    /// 16 kHz, mono, -1...1. Silence is added when it is too short; no samples give an empty text. One at a time: a
    /// second call waits. When its task is cancelled it throws a `CancellationError` at once, and the model may compute
    /// a little longer. Else it throws a `TranscriptionError`.
    func transcribe(_ samples: [Float]) async throws -> String
}

public enum TranscriptionError: Error, Equatable, Sendable, CustomNSError {
    /// The state is not `ready`.
    case notReady
    /// With the code of the library, for a log.
    case failed(code: Int)

    public var errorCode: Int {
        switch self {
        case .notReady: 0
        case .failed(let code): code
        }
    }
}

/// Why: the app says what went wrong and what helps, and its log may hold numbers only.
/// What: the call that failed, a reason that the user can do something about, and the code of the first error.
/// Test: `aFailedDownloadSaysWhyAndCanBeRepeated`
public struct ModelFailure: Error, Equatable, Sendable, CustomNSError {
    public enum Step: Equatable, Sendable { case download, prepare, remove }
    public enum Reason: Equatable, Sendable { case noNetwork, noSpace, other }
    public let step: Step
    public let reason: Reason
    public let code: Int
    public var errorCode: Int { code }

    public init(step: Step, reason: Reason, code: Int) {
        self.step = step
        self.reason = reason
        self.code = code
    }

    init(_ step: Step, _ error: any Error) {
        self.init(step: step, reason: Self.reason(error as NSError), code: (error as NSError).code)
    }

    private static func reason(_ error: NSError) -> Reason {
        switch (error.domain, error.code) {
        case (NSPOSIXErrorDomain, Int(ENOSPC)), (NSPOSIXErrorDomain, Int(EDQUOT)),
             (NSCocoaErrorDomain, CocoaError.Code.fileWriteOutOfSpace.rawValue):
            return .noSpace
        case (NSURLErrorDomain, let code) where offline.contains(URLError.Code(rawValue: code)):
            return .noNetwork
        default:
            // A disk without space can be the cause of another error.
            return (error.userInfo[NSUnderlyingErrorKey] as? NSError).map(reason) ?? .other
        }
    }

    private static let offline: Set<URLError.Code> = [
        .notConnectedToInternet, .networkConnectionLost, .cannotFindHost, .cannotConnectToHost, .dnsLookupFailed,
        .timedOut, .dataNotAllowed, .internationalRoamingOff
    ]
}
