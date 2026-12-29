import Foundation
import Observation

/// What a speech model on this Mac can do right now.
enum SpeechModelState: Equatable, Sendable {
    case notDownloaded
    /// 0...1.
    case downloading(Double)
    /// On this Mac but not in memory: after a start of the app, and after `release()`.
    case released
    /// Being checked and loaded into memory; the first time can take minutes.
    case preparing
    case ready
    /// The files on this Mac are not the expected ones. `download()` replaces them.
    case damaged
    /// A download or a preparation ended with this reason, a sentence for the user.
    case failed(String)
}

/// Why: dictation can use a speech model that runs on this Mac; the package with the model is connected
/// through this protocol only (#14631).
/// What: a model that turns one complete recording into one final text. The four calls that return
/// nothing answer at once and report through `state`. A call that does not fit the state does nothing.
/// Nothing is downloaded before `download()`, and a relaunch does not continue a download.
/// Test: `ModelDictationTests` with a fake.
@MainActor protocol SpeechModel: AnyObject, Observable, Sendable {
    /// Shown to the user, such as "Sample model".
    var name: String { get }
    /// The size of the download.
    var downloadBytes: Int64 { get }
    /// Observable, so that settings and the microphone button follow it.
    var state: SpeechModelState { get }

    /// From `notDownloaded`, `damaged` or `failed`. Files that are here and whole are not fetched again.
    /// Goes on with the preparation, so it ends in `ready`, `damaged` or `failed`.
    func download()
    /// Back to `notDownloaded`; the partial files are deleted.
    func cancelDownload()
    /// From `released`: `preparing`, then `ready`, `damaged` or `failed`. The app calls it when the chat opens.
    func prepare()
    /// Gives the memory back. The files stay.
    func release()
    /// The words in `samples`: 16 kHz, mono, -1...1, of any length from one sample on; the model adds silence
    /// where it needs more. Empty when nobody spoke. Works off the main actor. Calls may overlap: the model
    /// answers them one after the other. It keeps no samples after the answer. Throws outside `ready`.
    func transcribe(_ samples: [Float]) async throws -> String
}

/// The one place that says which speech model this build has.
@MainActor enum SpeechModels {
    /// #14631: none yet, so dictation works with Apple's recognition as before.
    static let builtIn: (any SpeechModel)? = nil
}
