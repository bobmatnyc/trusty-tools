import Foundation

/// Why: an app chooses its speech engine, and an engine with large dependencies lives in its own target.
/// What: makes one `RecognitionRequest` at a time for `Dictation`. Dictation may begin a request before
/// it cancels the previous one. Creating a recognizer must not ask for permission.
/// Test: `FakeRecognizer` stands in for it in `DictationCoreTests`.
public protocol DictationRecognizer: Sendable {
    /// Asks for permission if needed and checks that recognition is available. Throw a
    /// `DictationError` to choose the message; any other error becomes `.recognitionFailed`.
    func requestAccess() async throws
    /// The same engine, but audio never leaves the device. Its `requestAccess` and `begin` throw
    /// `DictationError.onDeviceRecognitionUnavailable` when that is impossible. An engine without servers
    /// returns itself.
    func onDeviceOnly() -> any DictationRecognizer
    /// Starts one request. Call `receive` in order, on any thread. Dictation ignores what a
    /// cancelled request reports.
    func begin(_ receive: @escaping @Sendable (RecognitionEvent) -> Void) throws -> any RecognitionRequest
}

/// Why: a long dictation needs several requests, each fed separately.
/// What: takes mono Float32 samples at `StreamingCapture.sampleRate`. Calls come from one queue and
/// must not block it.
/// Test: `FakeRequest` stands in for it in `DictationCoreTests`.
public protocol RecognitionRequest: Sendable {
    func append(_ samples: [Float])
    /// No more audio follows; the last result may.
    func endAudio()
    func cancel()
}

/// Why: partial results may correct, repeat or restart the text, and audio times tell which.
/// What: `text` is the engine's whole current text. `span` is the audio it covers, in seconds of
/// the request, or nil when the engine gave no times. A final result ends its request.
/// Test: `audioTimesTellNewWordsFromACorrection`
public struct RecognitionResult: Sendable, Equatable {
    public let text: String
    public let span: ClosedRange<Double>?
    public let isFinal: Bool

    public init(text: String, span: ClosedRange<Double>? = nil, isFinal: Bool = false) {
        self.text = text
        self.span = span
        self.isFinal = isFinal
    }
}

/// Why: an engine that heard nothing ends its request too, and that is not an error.
/// What: a final result, `ended` and `failed` each end the request. `ended` keeps the text so far.
/// Test: `anEndWithoutTextKeepsTheWordsHeardBefore`, `aRecognizerErrorCarriesTheWords`
public enum RecognitionEvent: Sendable {
    case result(RecognitionResult)
    case ended
    case failed(any Error)
}
