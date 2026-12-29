import Foundation
import LocalSpeech
import Observation
import TrustyVoiceParakeet

/// What a speech model on this Mac can do right now.
enum SpeechModelState: Equatable, Sendable {
    /// Nobody has looked at the files yet.
    case unknown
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
    /// A download or a preparation ended with this reason, for the user. `downloaded`: the files are here, so
    /// `prepare()` is the next try, not a new download.
    case failed(String, downloaded: Bool)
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
    /// For the settings: its languages, its makers and its license.
    var about: String { get }
    /// The size of the download.
    var downloadBytes: Int64 { get }
    /// Observable, so that settings and the microphone button follow it.
    var state: SpeechModelState { get }

    /// From `notDownloaded`, `damaged` or `failed`. Files that are here and whole are not fetched again.
    /// Goes on with the preparation, so it ends in `ready`, `damaged` or `failed`.
    func download()
    /// Back to `notDownloaded`; the partial files are deleted.
    func cancelDownload()
    /// From `released`, and from `failed` with the files here: `preparing`, then `ready`, `damaged`, `failed`, or
    /// `notDownloaded` when files are gone. The app calls it when the chat opens.
    func prepare()
    /// Gives the memory back. The files stay.
    func release()
    /// The words in `samples`: 16 kHz, mono, -1...1, of any length from one sample on; the model adds silence
    /// where it needs more. Empty when nobody spoke. Works off the main actor. Calls may overlap: the model
    /// answers them one after the other. It keeps no samples after the answer. Throws outside `ready`.
    func transcribe(_ samples: [Float]) async throws -> String
}

/// The one place that says which speech model this build has.
/// Test: `testOnlyTheAppHasAModelFolder`.
@MainActor enum SpeechModels {
    /// One for the whole app, because two engines must not share a folder (#14631).
    static let builtIn: (any SpeechModel)? = folder(info: Bundle.main.infoDictionary).map { folder in
        let model = LocalSpeechModel(engine: ModelEngine.parakeet(in: folder))
        model.start()
        return model
    }

    /// For all models of the app. Nil outside the app bundle, so that a test run never sees the user's files.
    nonisolated static func folder(info: [String: Any]?) -> URL? {
        guard info?["TAAppIDPrefix"] is String, let id = info?["CFBundleIdentifier"] as? String, !id.isEmpty else { return nil }
        return URL.applicationSupportDirectory.appending(path: id + "/Models", directoryHint: .isDirectory)
    }
}
