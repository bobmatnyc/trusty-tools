import AVFAudio
import Speech

/// Why: when the speech model fails after the user has spoken, the words must not be lost (#14631).
/// What: Apple's recognition of a complete recording that is still in memory. Never asks for a permission.
/// Test: physical; `ModelDictationTests` puts a fake in its place.
enum AppleRecording {
    @MainActor static func words(in samples: [Float]) async throws -> String {
        guard SFSpeechRecognizer.authorizationStatus() == .authorized,
              let recognizer = SFSpeechRecognizer(), recognizer.isAvailable else {
            throw ChatError(DictationEngine.appleName + " is unavailable.")
        }
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = false
        request.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition
        let (texts, writer) = AsyncThrowingStream<String, any Error>.makeStream()
        let task = recognizer.recognitionTask(with: request) { @Sendable result, error in
            if let result, result.isFinal {
                writer.yield(result.bestTranscription.formattedString)
                writer.finish()
            } else if let error {
                writer.finish(throwing: error)
            }
        }
        defer {
            task.cancel()
            withExtendedLifetime(recognizer) {}
        }
        let step = Int(SampleCollector.rate)
        for start in stride(from: 0, to: samples.count, by: step) {
            let part = samples[start..<min(start + step, samples.count)]
            guard let buffer = AVAudioPCMBuffer(pcmFormat: SampleCollector.format, frameCapacity: AVAudioFrameCount(part.count)),
                  let target = buffer.floatChannelData?[0] else { throw ChatError("The recording could not be read.") }
            buffer.frameLength = AVAudioFrameCount(part.count)
            part.withUnsafeBufferPointer { source in
                if let base = source.baseAddress { target.update(from: base, count: source.count) }
            }
            request.append(buffer)
        }
        request.endAudio()
        for try await text in texts { return text }
        throw CancellationError()
    }
}
