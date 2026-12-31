import ConversationTester
import Foundation
import TrustyVoiceKit

/// Why: the conversation plays Marin through TrustyVoiceKit, and only the gateway has the key for her.
/// What: one signed request for each part, in the session of the turns. Cancelling the reader closes the request. It
/// makes no second try and has no other voice.
/// Test: `MarinVoiceTests`
final class MarinVoice: SpeechSource {
    let sampleRate = 24_000.0
    private let link: AssistantLink

    init(link: AssistantLink) { self.link = link }

    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        let (stream, output) = AsyncThrowingStream.makeStream(of: [Float].self, throwing: (any Error).self)
        let work = Task { [link] in
            do {
                try await link.speak(text) { samples in output.yield(samples) }
                output.finish()
            } catch let error as URLError where error.code == .timedOut {
                output.finish(throwing: SpeechSourceError.timedOut)
            } catch {
                let isClosed = Task.isCancelled || error is CancellationError
                output.finish(throwing: isClosed ? CancellationError() : LinkProblem(MarinProblem(error)))
            }
        }
        output.onTermination = { _ in work.cancel() }
        return stream
    }
}
