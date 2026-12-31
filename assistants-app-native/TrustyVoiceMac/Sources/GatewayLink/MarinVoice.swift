import ConversationTester
import Foundation
import TrustyVoiceKit

/// Why: the conversation plays Marin through TrustyVoiceKit, and only the gateway has the key for her.
/// What: one signed request for each part, in the session of the turns, with the id of the conversation (#14837). Cancelling the reader closes the request. It
/// makes no second try and has no other voice.
/// Test: `MarinVoiceTests`
final class MarinVoice: SpeechSource {
    let sampleRate = 24_000.0
    private let link: AssistantLink
    private let ticket: MarinTicket

    init(link: AssistantLink, ticket: MarinTicket) {
        self.link = link
        self.ticket = ticket
    }

    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        let (stream, output) = AsyncThrowingStream.makeStream(of: [Float].self, throwing: (any Error).self)
        let work = Task { [link, ticket] in
            do {
                try await link.speak(text, conversation: ticket.use()) { samples in output.yield(samples) }
                output.finish()
            } catch let error as URLError where error.code == .timedOut {
                output.finish(throwing: SpeechSourceError.timedOut)
            } catch let error as SpeechRefusal where MarinRefusal(status: error.status, body: error.body) != .unusableAnswer {
                let refusal = MarinRefusal(status: error.status, body: error.body)
                output.finish(throwing: LinkProblem(refusal.message(), turn: .sent, endsListening: false))
            } catch {
                let isClosed = Task.isCancelled || error is CancellationError
                output.finish(throwing: isClosed ? CancellationError() : LinkProblem(MarinProblem(error)))
            }
        }
        output.onTermination = { _ in work.cancel() }
        return stream
    }
}
