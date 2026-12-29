import Foundation
import os
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// The hands-free conversation with a paired Mac, both played by fakes.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct AssistantConversationTests {
    private let rig: Rig
    private let wall = OSAllocatedUnfairLock(initialState: Date(timeIntervalSince1970: 1_000_000))
    private let service = FakeConversation()
    private let model: ConversationModel

    init() {
        rig = Rig(clock: SignInClock(continuous: { 0 }, wall: { [wall] in wall.withLock { $0 } }))
        model = ConversationModel(service: service, replies: AssistantReplies(link: rig.link))
    }

    private func pair() async throws {
        await rig.pair()
        try #require(rig.link.phase == .ready)
    }

    private func listen() async throws {
        let starts = service.stream.starts
        model.start()
        try await until { service.stream.starts > starts }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.listening)
        try await until { model.activity == .listening }
    }

    private func say(_ words: String...) {
        for text in words { service.stream.send(.turn(VoiceTurn(text: text, mayBeEcho: false, repeatsReply: false, isComplete: true))) }
    }

    private func settle() async { for _ in 0..<50 { await Task.yield() } }
    private var posts: Int { rig.mac.count(FakeMac.turnPath) }

    // MARK: Labels

    @Test func onlyTheLocalTestIsLabelledAsOne() async throws {
        try await listen()
        say("one")
        try await until { service.spoken == ["You said: one"] }
        #expect(model.messages.map(\.author) == [.user, .localTest])
        await model.stop()
        try await pair()
        try await listen()
        say("two")
        try await until { service.spoken.last == "It is noon." }
        #expect(model.messages.map(\.author) == [.user, .localTest, .user, .reply])
        #expect(Message.Author.localTest.title == "Local test reply")
        #expect(Message.Author.reply.title == "Your assistant")
        await model.stop()
    }

    // MARK: Giving up

    @Test func stopCancelsTheAskOnTheMac() async throws {
        try await pair()
        rig.mac[FakeMac.streamPath] = .silence
        try await listen()
        say("one")
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        await model.stop()
        #expect(model.drafts.map(\.wasSent) == [true])
        try await until { rig.mac.count(FakeMac.cancelPath) == 1 && !rig.link.isAsking }
        #expect(posts == 1)
        #expect(model.drafts.map(\.wasSent) == [true])
    }

    /// The Mac has the turn, and the app does not know its id yet.
    @Test func aStopDuringThePostStillCancelsTheAsk() async throws {
        try await pair()
        guard case .json(let status, let receipt)? = rig.mac[FakeMac.turnPath] else { Issue.record("no receipt"); return }
        rig.mac[FakeMac.turnPath] = .late(status, receipt)
        try await listen()
        say("one")
        try await until { posts == 1 }
        await model.stop()
        try await until { rig.mac.count(FakeMac.cancelPath) == 1 && !rig.link.isAsking }
        #expect(rig.mac.count(FakeMac.streamPath) == 0, "so the assistant never started")
        #expect(model.drafts.map(\.wasSent) == [true])
    }

    @Test func aStopBeforeThePostLeavesACardThatWasNotSent() async throws {
        try await pair()
        rig.mac["/api/assistants"] = .silence
        try await listen()
        say("one")
        try await until { rig.mac.count("/api/assistants") == 1 }
        await model.stop()
        try await until { model.drafts.map(\.wasSent) == [false] }
        #expect(posts == 0)
    }

    /// The limit frees the queue while the link still cancels on the Mac. The next turn waits for that.
    @Test func theTurnAfterTheLimitIsSentAndNotRefused() async throws {
        let model = ConversationModel(service: service, replies: AssistantReplies(link: rig.link), answerLimit: .seconds(4))
        try await pair()
        let answer = rig.mac[FakeMac.streamPath]
        rig.mac[FakeMac.streamPath] = .silence
        rig.mac[FakeMac.cancelPath] = .late(200, #"{"turn_id":"TURN","state":"interrupted"}"#)
        model.start()
        try await until { service.stream.starts == 1 }
        service.stream.send(.microphone(isOpen: true))
        say("one", "two")
        try await until { rig.mac.count(FakeMac.cancelPath) == 1 }
        rig.mac[FakeMac.streamPath] = answer
        try await until { service.spoken == ["It is noon."] }
        #expect(model.drafts.map(\.text) == ["one"])
        #expect(model.drafts.map(\.wasSent) == [true])
        #expect(model.notices.count == 1)
        #expect(posts == 2)
        await model.stop()
    }

    /// The microphone is off, so only the link can end the turn of a tapped card.
    @Test func aCardThatWaitsWhenTheAppLeavesIsNotSent() async throws {
        try await pair()
        rig.mac[FakeMac.streamPath] = .silence
        rig.mac[FakeMac.cancelPath] = .late(200, #"{"turn_id":"TURN","state":"interrupted"}"#)
        try await listen()
        say("one")
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        await model.stop()
        model.drafts.append(Draft(text: "two"))
        let sending = Task { await model.send(model.drafts[1].id) }
        try await until { model.isAnswering && rig.mac.count(FakeMac.cancelPath) == 1 }
        await settle()
        let leaving = rig.link.leaveScreen(holding: FakeBackgroundTime())
        await model.stop(because: "the app left the screen")
        await leaving?.value
        await sending.value
        #expect(posts == 1)
        #expect(model.drafts.map(\.text) == ["one", "two"])
        #expect(model.drafts.map(\.wasSent) == [true, false])
    }

    // MARK: A lost link

    enum Loss: CaseIterable { case locked, unpaired, unreachable, expired, postLost, answerLost }

    /// One turn finds out. Listening ends with one message, and no other turn is tried.
    @Test(arguments: Loss.allCases)
    func aLostLinkEndsListeningAndKeepsTheTurns(loss: Loss) async throws {
        try await pair()
        try await listen()
        switch loss {
        case .locked: rig.link.lock()
        case .unpaired: rig.link.unpair()
        case .unreachable: rig.mac["/api/assistants"] = .fail(.notConnectedToInternet)
        case .expired: rig.mac["/api/assistants"] = .json(401, "{}")
        case .postLost: rig.mac[FakeMac.turnPath] = .fail(.networkConnectionLost)
        case .answerLost: rig.mac[FakeMac.streamPath] = .fail(.networkConnectionLost)
        }
        say("one", "two", "three")
        try await until { !model.microphone.state.isRunning }
        await settle()
        let mayBeSent = loss == .postLost || loss == .answerLost
        #expect(model.drafts.map(\.text) == ["one", "two", "three"])
        #expect(model.drafts.map(\.wasSent) == [mayBeSent, false, false])
        #expect(model.notices.count == 1)
        #expect(model.messages.isEmpty)
        #expect(posts == (mayBeSent ? 1 : 0))
        #expect(service.spoken.isEmpty)
    }

    @Test func aClockSetBackSendsNoTurnAndTheMessageShows() async throws {
        try await pair()
        try await listen()
        wall.withLock { $0 -= SignInWindow.wallTolerance + 1 }
        say("one")
        try await until { !model.notices.isEmpty || !service.spoken.isEmpty }
        #expect(posts == 0)
        #expect(model.notices.map(\.text) == ["Not sent. " + SignInExpiry.clockBack.message])
        #expect(model.drafts.map(\.text) == ["one"])
        #expect(model.drafts.map(\.wasSent) == [false])
        #expect(rig.link.phase == .locked)
        await model.stop()
    }

    // MARK: Short answers

    @Test func aShortYesStaysACardAlsoAfterATap() async throws {
        try await pair()
        try await listen()
        say("Yes.", "two")
        try await until { service.spoken == ["It is noon."] }
        #expect(model.microphone.state == .open)
        #expect(model.notices.isEmpty)
        let card = try #require(model.drafts.first)
        #expect(card.refusal == LinkError.approval.localizedDescription)
        #expect(!card.wasSent)
        service.stream.send(.replyEnded(.init(end: .finished, failedParts: 0)))
        await settle()
        await model.send(card.id)
        #expect(posts == 1)
        #expect(model.drafts.map(\.id) == [card.id])
        model.drafts[0].text = "Yes, go on."
        await model.send(card.id)
        #expect(posts == 2)
        #expect(model.drafts.isEmpty)
        await model.stop()
    }

    // MARK: Start

    @Test func aStartUnlocksBeforeTheMicrophoneOpens() async throws {
        try await pair()
        rig.link.lock()
        rig.mac["/mobile/challenge"] = .silence
        model.start()
        try await until { rig.mac.count("/mobile/challenge") == 2 }
        #expect(service.stream.starts == 0)
        await model.stop()
        #expect(model.microphone.state == .closed, "a stop does not wait for the Mac")
        #expect(service.stream.starts == 0)
        #expect(model.notices.isEmpty)
        try await until { rig.link.phase == .locked }
        rig.mac["/mobile/challenge"] = .json(200, #"{"challenge":"\#(FakeMac.handle)"}"#)
        try await listen()
        #expect(rig.link.phase == .ready)
        await model.stop()
    }

    @Test func aFailedUnlockKeepsTheMicrophoneClosed() async throws {
        try await pair()
        rig.link.lock()
        rig.mac["/mobile/challenge"] = .fail(.cannotConnectToHost)
        model.start()
        try await until { !model.notices.isEmpty }
        #expect(model.notices.map(\.text) == [LinkError.unreachable.localizedDescription])
        #expect(model.microphone.state == .closed)
        #expect(service.stream.starts == 0)
    }
}
