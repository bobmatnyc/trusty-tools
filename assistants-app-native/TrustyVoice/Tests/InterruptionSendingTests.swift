import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// Why: an interruption is worth nothing if the correction is lost, sent twice or asked in a new chat.
/// What: the app's half of `InterruptionTests` in the package: a fake Mac gives the long answer, and the events of the
/// package are played in the order that `InterruptionTests` proves. No microphone, voice or network.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct InterruptionSendingTests {
    private static let question = "Which letters came today"
    private static let answer = "There are three letters today. The first one is from the bank. The second one is from your sister."
    private static let correction = "Actually, give me just the first one"
    private let rig = Rig()
    private let service = FakeConversation()
    private let model: ConversationModel

    init() { model = ConversationModel(service: service, replies: AssistantReplies(link: rig.link)) }

    private func settle() async { for _ in 0..<50 { await Task.yield() } }
    private func stream(_ text: String) -> FakeMac.Reply {
        .stream("event: chunk\ndata: {\"text\": \"\(text)\"}\n\nevent: done\ndata: {}\n\n")
    }
    /// What the Mac got as turns: the text and the chat of each.
    private var posts: [[String: String]] {
        rig.mac.requests.filter { $0.route == FakeMac.turnPath }
            .compactMap { try? JSONDecoder().decode([String: String].self, from: $0.body) }
    }

    /// The long answer is being spoken, and somebody is heard.
    private func pausedAnswer() async throws {
        await rig.pair()
        rig.mac[FakeMac.streamPath] = stream(Self.answer)
        model.start()
        try await until { service.stream.starts == 1 }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.listening)
        service.stream.send(.turn(VoiceTurn(text: Self.question)))
        try await until { service.spoken == [Self.answer] }
        rig.mac[FakeMac.streamPath] = stream("The bank wrote to you.")
        service.stream.send(.speaking)
        service.stream.send(.replyPaused)
        try await until { model.activity == .replyPaused }
    }

    private func interrupt(with turn: VoiceTurn) {
        for event in [.replyEnded(.init(end: .interruptedByUser)), .listening, .text(turn.text), .turn(turn)] as [ConversationEvent] {
            service.stream.send(event)
        }
    }

    @Test func theCorrectionIsSentOnceInTheSameChat() async throws {
        try await pausedAnswer()
        interrupt(with: VoiceTurn(text: Self.correction))
        try await until { service.spoken.count == 2 }
        await settle()
        #expect(posts.map { $0["text"] } == [Self.question, Self.correction])
        #expect(posts.map { $0["thread_id"] } == [FakeMac.thread, FakeMac.thread])
        #expect(rig.mac.count("/api/assistants/izzie/threads") == 1)
        #expect(service.spoken == [Self.answer, "The bank wrote to you."], "the old answer is not spoken again")
        #expect(model.messages.map(\.text) == [Self.question, Self.answer, Self.correction, "The bank wrote to you."])
        #expect(model.drafts.isEmpty && model.waiting.isEmpty && model.notices.isEmpty)
        #expect(model.activity == .listening)
        #expect(model.microphone.state == .open)
        await model.stop()
    }

    @Test func aCoughSendsNothing() async throws {
        try await pausedAnswer()
        service.stream.send(.replyResumed)
        try await until { model.activity == .speaking }
        service.stream.send(.replyEnded(.init(end: .finished)))
        service.stream.send(.listening)
        try await until { model.activity == .listening }
        await settle()
        #expect(posts.count == 1)
        #expect(service.spoken.count == 1)
        #expect(model.drafts.isEmpty)
        await model.stop()
    }

    @Test func aShortStopIsKeptAsACardAndListeningGoesOn() async throws {
        try await pausedAnswer()
        interrupt(with: VoiceTurn(text: "Stop", mayBeEcho: true))
        try await until { !model.drafts.isEmpty }
        await settle()
        #expect(model.drafts.map(\.text) == ["Stop"])
        #expect(posts.count == 1)
        #expect(service.spoken.count == 1)
        #expect(model.activity == .listening)
        #expect(model.microphone.state == .open)
        await model.stop()
    }
}
