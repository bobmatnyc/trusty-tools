import Foundation
import Testing
import TrustyVoiceKit

/// Hears nothing, so the test needs no speech permission.
private struct DeafRecognizer: DictationRecognizer, RecognitionRequest {
    func requestAccess() async throws {}
    func onDeviceOnly() -> any DictationRecognizer { self }
    func begin(_ receive: @escaping @Sendable (RecognitionEvent) -> Void) throws -> any RecognitionRequest { self }
    func append(_ samples: [Float]) {}
    func endAudio() {}
    func cancel() {}
}

private struct SilentSpeech: SpeechSource {
    let sampleRate = 24_000.0
    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> { AsyncThrowingStream { $0.finish() } }
}

/// A hand test, see README.md: it opens the real microphone and speaker and plays nothing.
@Suite(.timeLimit(.minutes(1))) struct EchoRemovalDeviceTests {
    nonisolated static let isOn = ProcessInfo.processInfo.environment["TRUSTY_VOICE_DEVICES"] == "1"

    @Test(.enabled(if: EchoRemovalDeviceTests.isOn)) func echoRemovalStartsOnThisMac() async throws {
        let conversation = VoiceConversation(recognizer: DeafRecognizer(), speech: SilentSpeech(), echo: .systemRemoval)
        var hasStarted = false
        for await event in try await conversation.start() {
            if event == .listening { hasStarted = true; break }
            if case .ended(let outcome) = event { Issue.record("\(String(describing: outcome.error))") }
        }
        #expect(hasStarted)
        #expect(conversation.output.name != nil && conversation.output.isPresent == true)
        print("Output: \(conversation.output)")
        await conversation.stop()
    }
}
