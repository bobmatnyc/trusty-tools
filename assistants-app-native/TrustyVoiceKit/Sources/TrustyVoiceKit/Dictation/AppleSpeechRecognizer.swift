import AVFAudio
import Speech

/// Why: Apple's Speech framework needs no download and adds no dependency.
/// What: recognises `locale`, on the device when the system supports that and otherwise through
/// Apple's servers. `onDeviceOnly()` never uses the servers; `VoiceConversation` applies it by default. `contextualStrings` are names the engine should expect. Creating it asks for
/// nothing; `requestAccess` asks for speech permission. The app's Info.plist must carry
/// `NSSpeechRecognitionUsageDescription`.
/// Test: `speechReportsBecomeEvents`, `onDeviceOnlyNeverFallsBackToServers`; live recognition needs a device.
public final class AppleSpeechRecognizer: DictationRecognizer, @unchecked Sendable {
    /// Nil when Apple does not support the locale. Its properties are set only in `init`.
    private let recognizer: SFSpeechRecognizer?
    private let contextualStrings: [String]
    private let isOnDeviceOnly: Bool

    public init(locale: Locale, contextualStrings: [String] = []) {
        recognizer = SFSpeechRecognizer(locale: locale)
        self.contextualStrings = contextualStrings
        isOnDeviceOnly = false
        // The default is the main queue, which would let a busy screen delay the results.
        let reports = OperationQueue()
        reports.maxConcurrentOperationCount = 1
        reports.qualityOfService = .userInitiated
        recognizer?.queue = reports
    }

    private init(onDeviceOnly other: AppleSpeechRecognizer) {
        recognizer = other.recognizer
        contextualStrings = other.contextualStrings
        isOnDeviceOnly = true
    }

    public func onDeviceOnly() -> any DictationRecognizer { AppleSpeechRecognizer(onDeviceOnly: self) }

    /// Whether a request must stay on the device. The support can change while the app runs.
    static func staysOnDevice(only: Bool, supported: Bool) throws -> Bool {
        guard supported || !only else { throw DictationError.onDeviceRecognitionUnavailable }
        return supported
    }

    public func requestAccess() async throws {
        var status = SFSpeechRecognizer.authorizationStatus()
        if status == .notDetermined {
            status = await withCheckedContinuation { continuation in
                SFSpeechRecognizer.requestAuthorization { @Sendable value in continuation.resume(returning: value) }
            }
        }
        guard status == .authorized else { throw DictationError.speechPermissionDenied }
        guard recognizer?.isAvailable == true else { throw DictationError.recognizerUnavailable }
        _ = try Self.staysOnDevice(only: isOnDeviceOnly, supported: recognizer?.supportsOnDeviceRecognition == true)
    }

    public func begin(_ receive: @escaping @Sendable (RecognitionEvent) -> Void) throws -> any RecognitionRequest {
        guard let recognizer else { throw DictationError.recognizerUnavailable }
        let staysOnDevice = try Self.staysOnDevice(only: isOnDeviceOnly,
                                                   supported: recognizer.supportsOnDeviceRecognition)
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = staysOnDevice
        request.contextualStrings = contextualStrings
        request.taskHint = .dictation
        let task = recognizer.recognitionTask(with: request) { @Sendable result, error in
            let heard = result.map {
                RecognitionResult(text: $0.bestTranscription.formattedString,
                                  span: Self.span($0.bestTranscription.segments.map { ($0.timestamp, $0.duration) }),
                                  isFinal: $0.isFinal)
            }
            Self.events(heard, error).forEach(receive)
        }
        return AppleSpeechRequest(request: request, task: task)
    }

    /// "No speech" is how the framework ends a silent request.
    static func events(_ result: RecognitionResult?, _ error: (any Error)?) -> [RecognitionEvent] {
        var events: [RecognitionEvent] = []
        if let result { events.append(.result(result)) }
        if let error {
            let problem = error as NSError
            let noSpeech = problem.domain == "kAFAssistantErrorDomain" && problem.code == 1110
            events.append(noSpeech ? .ended : .failed(error))
        }
        return events
    }

    /// Partial results often carry no times; then every segment reads zero.
    static func span(_ segments: [(start: Double, duration: Double)]) -> ClosedRange<Double>? {
        guard let first = segments.first, let last = segments.last else { return nil }
        let end = last.start + last.duration
        return end > 0 && end >= first.start ? first.start...end : nil
    }
}

/// `Dictation` calls it on one queue only.
private final class AppleSpeechRequest: RecognitionRequest, @unchecked Sendable {
    private static let format = AVAudioFormat(standardFormatWithSampleRate: StreamingCapture.sampleRate, channels: 1)!
    private let request: SFSpeechAudioBufferRecognitionRequest
    private let task: SFSpeechRecognitionTask

    init(request: SFSpeechAudioBufferRecognitionRequest, task: SFSpeechRecognitionTask) {
        self.request = request
        self.task = task
    }

    func append(_ samples: [Float]) {
        guard !samples.isEmpty else { return }
        guard let buffer = AVAudioPCMBuffer(pcmFormat: Self.format, frameCapacity: AVAudioFrameCount(samples.count)),
              let target = buffer.floatChannelData?[0] else {
            preconditionFailure("A float PCM buffer always has channel data")
        }
        buffer.frameLength = AVAudioFrameCount(samples.count)
        for (index, sample) in samples.enumerated() { target[index] = sample }
        request.append(buffer)
    }

    func endAudio() { request.endAudio() }
    func cancel() { task.cancel() }
}
