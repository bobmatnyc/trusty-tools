import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// The wait for the wake phrase as the app shows and drives it. The package finds the phrase (`WakeWaitTests`).
@MainActor @Suite(.timeLimit(.minutes(1)))
struct WakeModelTests {
    private let service = FakeConversation()
    private let replies = FakeReplies()
    private let suite = "wake-\(UUID().uuidString)"
    private let defaults: UserDefaults
    private let model: ConversationModel

    init() throws {
        defaults = try #require(UserDefaults(suiteName: suite))
        model = ConversationModel(service: service, replies: replies, defaults: defaults)
    }

    /// The tests leave no settings behind.
    private func clean() { defaults.removePersistentDomain(forName: suite) }
    private func settle() async { for _ in 0..<50 { await Task.yield() } }

    private func wait(_ model: ConversationModel) async throws {
        let starts = service.stream.starts
        model.usesWakePhrase = true
        model.startWaiting()
        try await until { service.stream.starts > starts }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.waiting)
        try await until { model.activity == .waiting }
    }

    @Test func itIsOffAtFirstAndTheChoiceIsKept() async {
        defer { clean() }
        #expect(!model.usesWakePhrase)
        model.startWaiting()
        #expect(model.microphone.state == .closed)
        model.usesWakePhrase = true
        let next = ConversationModel(service: service, replies: replies, defaults: defaults)
        #expect(next.usesWakePhrase)
        await settle()
        #expect(service.stream.starts == 0, "the setting opens nothing")
        #expect(!next.keepsScreenOn)
    }

    @Test func onlyTheTapForItWaits() async throws {
        defer { clean() }
        try await wait(model)
        #expect(service.awaited == .heyTrusty)
        #expect(model.keepsScreenOn)
        await model.stop()
        #expect(!model.keepsScreenOn)
        model.start()
        try await until { service.stream.starts == 2 }
        #expect(service.awaited == nil)
        #expect(!model.keepsScreenOn)
        await model.stop()
    }

    @Test func theFirstTurnIsSentOnceAndTheEndIsNoNewWait() async throws {
        defer { clean() }
        try await wait(model)
        #expect(ConversationModel.Activity.waiting.title != ConversationModel.Activity.listening.title)
        service.stream.send(.listening)
        service.stream.send(.text("what is on my calendar"))
        try await until { model.activity == .listening && model.liveText == "what is on my calendar" }
        service.stream.send(.turn(VoiceTurn(text: "what is on my calendar")))
        try await until { service.spoken == ["re: what is on my calendar"] }
        await model.stop()
        await settle()
        #expect(replies.sent == ["what is on my calendar"])
        #expect(service.stream.starts == 1)
        #expect(model.activity == .idle)
        #expect(model.microphone.state == .closed)
    }

    @Test func aPhraseTakenBackLeavesNoWords() async throws {
        defer { clean() }
        try await wait(model)
        service.stream.send(.listening)
        service.stream.send(.text("board"))
        try await until { model.liveText == "board" }
        service.stream.send(.waiting)
        try await until { model.activity == .waiting }
        #expect(model.liveText.isEmpty)
        await model.stop()
        #expect(model.drafts.isEmpty)
        #expect(replies.sent.isEmpty)
        #expect(model.notices.isEmpty, "the user stopped it")
    }

    @Test(arguments: [DictationError.interrupted, .audioDeviceDisconnected, .onDeviceRecognitionUnavailable])
    func aWaitThatEndsByItselfSaysWhyAndStaysOff(_ error: DictationError) async throws {
        defer { clean() }
        try await wait(model)
        service.stream.finish(.ended(.init(error: .listening(error))))
        try await until { model.microphone.state == .closed }
        await settle()
        #expect(model.notices.map(\.text) == [ConversationError.listening(error).localizedDescription])
        #expect(service.stream.starts == 1)
        #expect(!model.keepsScreenOn)
    }

    @Test func leavingTheScreenEndsTheWaitWithAMessage() async throws {
        defer { clean() }
        try await wait(model)
        await model.leaveScreen()
        await settle()
        #expect(model.microphone.state == .closed)
        #expect(model.notices.count == 1)
        #expect(service.stream.starts == 1, "it does not start by itself")
        model.start()
        try await until { service.stream.starts == 2 }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.listening)
        try await until { model.activity == .listening }
        await model.leaveScreen()
        #expect(model.notices.isEmpty, "only a wait needs it")
    }

    /// The answer to the first card comes after a phrase that is then taken back, that to the second one during the
    /// wait. Both stay on the screen. `aCorrectedPhraseEndsAReplyThatHasNotPlayed` proves that the first one is silent.
    @Test func aCardSentDuringTheWaitIsNotSpoken() async throws {
        defer { clean() }
        try await wait(model)
        service.isWaiting = true
        replies.isHeld = true
        model.drafts = [Draft(text: "one"), Draft(text: "two")]
        let cards = model.drafts.map(\.id)
        let sending = Task { await model.send(cards[0]) }
        try await until { replies.sent == ["one"] }
        service.isWaiting = false
        service.stream.send(.listening)
        try await until { model.activity == .listening }
        replies.isHeld = false
        await sending.value
        #expect(service.spoken == ["re: one"])
        service.isWaiting = true
        service.stream.send(.replyEnded(.init(end: .stopped)))
        service.stream.send(.waiting)
        try await until { model.activity == .waiting }
        await model.send(cards[1])
        #expect(replies.sent == ["one", "two"])
        #expect(service.spoken == ["re: one"])
        #expect(model.messages.map(\.text) == ["one", "re: one", "two", "re: two"])
        #expect(model.notices.isEmpty)
        #expect(model.activity == .waiting)
        await model.stop()
    }

    @Test func aLockedMacIsUnlockedBeforeTheWait() async throws {
        defer { clean() }
        let rig = try await Rig.paired()
        let model = ConversationModel(service: service, replies: AssistantReplies(link: rig.link), defaults: defaults)
        rig.link.lock()
        rig.mac["/mobile/challenge"] = .fail(.cannotConnectToHost)
        model.usesWakePhrase = true
        model.startWaiting()
        try await until { !model.notices.isEmpty }
        #expect(service.stream.starts == 0, "without the unlock the microphone stays closed")
        rig.mac["/mobile/challenge"] = .json(200, #"{"challenge":"\#(FakeMac.handle)"}"#)
        try await wait(model)
        #expect(rig.link.phase == .ready)
        service.stream.send(.listening)
        service.stream.send(.turn(VoiceTurn(text: "Yes")))
        try await until { model.drafts.first?.refusal != nil }
        #expect(rig.mac.count(FakeMac.turnPath) == 0, "a short yes stays a card here too")
        await model.stop()
    }
}
