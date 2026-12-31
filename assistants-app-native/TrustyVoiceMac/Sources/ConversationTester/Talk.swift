import Foundation
import os
import TrustyVoiceKit

/// Why: the rules of the tester are tried without a microphone or a voice.
/// What: one conversation, from the open microphone to the closed one.
/// Test: `FakeTalk` stands in for it in `ConversationTesterModelTests`.
protocol Talk: Sendable {
    /// `.ended` is the last event.
    func start() async throws -> AsyncStream<ConversationEvent>
    /// The speaker as it is now. It is known once the microphone is open.
    var output: VoiceOutput { get }
    /// Call it only when no other reading is under way.
    func read(_ pieces: [SpokenPiece]) async throws
    /// Silent at once, and listening again.
    func stopReading() async
    func stop() async
    /// After an end with a `releaseError` the microphone can still be closing. Returns when it is closed.
    func waitUntilClosed() async
}

/// Why: turns, interruption and the echo check are those of the iPhone app.
/// What: TrustyVoiceKit's conversation with Apple's recognition on this Mac and the best installed Apple voice.
/// A reading that waits stays when the user goes on speaking, so that every turn is read back.
/// Test: by hand on a Mac.
final class KitTalk: Talk {
    private let voice: PacedVoice
    private let conversation: VoiceConversation

    init(locale: Locale, echo: EchoHandling) {
        voice = PacedVoice(AppleSpeechSource(locale: locale))
        conversation = VoiceConversation(recognizer: AppleSpeechRecognizer(locale: locale), speech: voice,
                                         keepsReply: { _ in true }, echo: echo)
    }

    func start() async throws -> AsyncStream<ConversationEvent> { try await conversation.start() }
    var output: VoiceOutput { conversation.output }

    func read(_ pieces: [SpokenPiece]) async throws {
        voice.expect(pieces)
        let (parts, writer) = AsyncStream.makeStream(of: String.self)
        for piece in pieces { writer.yield(piece.text) }
        writer.finish()
        try await conversation.speak(parts)
    }

    func stopReading() async { await conversation.stopReply() }
    func stop() async { await conversation.stop() }
    func waitUntilClosed() async { await conversation.waitUntilClosed() }
}

/// Why: the kit plays the parts of a reply without a gap.
/// What: the voice of another source, with the silence of the plan before each part. The silence comes together with
/// the first sound, so a part without sound still counts as failed.
/// Test: `eachPartGetsItsOwnPause`
final class PacedVoice: SpeechSource {
    private let source: any SpeechSource
    private let plan = OSAllocatedUnfairLock<[SpokenPiece]>(initialState: [])

    init(_ source: any SpeechSource) { self.source = source }

    var sampleRate: Double { source.sampleRate }

    /// The parts of the next reading.
    func expect(_ pieces: [SpokenPiece]) { plan.withLock { $0 = pieces } }

    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        // The kit skips parts without a letter or a digit.
        let pause = plan.withLock { plan -> Duration in
            guard let index = plan.firstIndex(where: { $0.text == text }) else { return .zero }
            defer { plan.removeFirst(index + 1) }
            return plan[index].pause
        }
        let silence = [Float](repeating: 0, count: Int(pause / .seconds(1) * sampleRate))
        let sound = source.audio(for: text)
        return AsyncThrowingStream { output in
            let task = Task {
                do {
                    var isFirst = true
                    for try await samples in sound where !samples.isEmpty {
                        if isFirst, !silence.isEmpty { output.yield(silence) }
                        isFirst = false
                        output.yield(samples)
                    }
                    output.finish()
                } catch {
                    output.finish(throwing: error)
                }
            }
            output.onTermination = { _ in task.cancel() }
        }
    }
}
