import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// Without a paired Mac nobody can answer, so the conversation neither listens nor repeats the user's words.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct PairingGuideTests {
    private let rig = Rig()
    private let service = FakeConversation()
    private let suite = "pairing-\(UUID().uuidString)"
    private let defaults: UserDefaults
    private let model: ConversationModel

    init() throws {
        defaults = try #require(UserDefaults(suiteName: suite))
        model = ConversationModel(service: service, replies: AssistantReplies(link: rig.link), defaults: defaults)
    }

    private func clean() { defaults.removePersistentDomain(forName: suite) }

    /// Taps Start, or Start waiting.
    private func tap(waits: Bool) {
        model.usesWakePhrase = waits
        if waits { model.startWaiting() } else { model.start() }
    }

    private func listen(waits: Bool) async throws {
        tap(waits: waits)
        try await until { service.stream.starts == 1 }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(waits ? .waiting : .listening)
        try await until { model.activity == (waits ? .waiting : .listening) }
    }

    /// Up to 3 s, so that a missing change fails the test and does not hold it.
    private func soon(_ ready: @MainActor () -> Bool) async throws -> Bool {
        let end = ContinuousClock.now + .seconds(3)
        while !ready(), ContinuousClock.now < end { try await Task.sleep(for: .milliseconds(5)) }
        return ready()
    }

    @Test func nothingIsRepeatedWithoutAMac() async throws {
        defer { clean() }
        let replies = AssistantReplies(link: rig.link)
        #expect(replies.notice.contains("Paired Devices"), "it says how to pair")
        await #expect(throws: LinkError.unpaired) { try await replies.prepare() }
        for _ in 0..<2 { await #expect(throws: LinkError.unpaired) { try await replies.reply(to: "Hello") } }
        #expect(rig.mac.requests.isEmpty)
    }

    @Test(arguments: [false, true])
    func aStartWithoutAMacOpensNoMicrophone(waits: Bool) async throws {
        defer { clean() }
        tap(waits: waits)
        try await until { !model.microphone.state.isRunning || service.stream.starts > 0 }
        #expect(service.stream.starts == 0)
        #expect(model.microphone.state == .closed)
        #expect(!model.keepsScreenOn)
        #expect(model.notices.map(\.text) == [LinkError.unpaired.localizedDescription])
        await model.stop()
    }

    @Test func aCardSentWithoutAMacStaysACard() async throws {
        defer { clean() }
        model.drafts = [Draft(text: "one")]
        await model.send(model.drafts[0].id)
        #expect(model.drafts.map(\.text) == ["one"])
        #expect(model.drafts.map(\.wasSent) == [false])
        #expect(model.messages.isEmpty)
        #expect(service.spoken.isEmpty)
        #expect(model.notices.map(\.text) == [LinkError.unpaired.localizedDescription])
    }

    @Test func aPairingThatEndsWhileListeningKeepsTheWords() async throws {
        defer { clean() }
        await rig.pair()
        try await listen(waits: false)
        service.stream.send(.turn(VoiceTurn(text: "one")))
        try await until { service.spoken == ["It is noon."] }
        service.stream.send(.replyEnded(.init(end: .finished)))
        service.stream.send(.text("half a turn"))
        try await until { model.liveText == "half a turn" }
        rig.link.unpair()
        #expect(try await soon { !model.microphone.state.isRunning && !model.notices.isEmpty })
        #expect(model.messages.map(\.text) == ["one", "It is noon."])
        #expect(model.drafts.map(\.text) == ["half a turn"])
        #expect(model.notices.map(\.text) == [LinkError.unpaired.localizedDescription])
        #expect(service.spoken.count == 1)
        await model.stop()
    }

    @Test func aPairingThatEndsWhileWaitingEndsTheWait() async throws {
        defer { clean() }
        await rig.pair()
        try await listen(waits: true)
        rig.link.unpair()
        #expect(try await soon { !model.microphone.state.isRunning && !model.notices.isEmpty })
        #expect(!model.keepsScreenOn)
        #expect(model.drafts.isEmpty)
        #expect(model.notices.count == 1)
        await model.stop()
    }

    @Test func dictationAndMeetingsNeedNoMac() async throws {
        defer { clean() }
        let store = temporaryStore(), dictation = FakeDictation(), meeting = FakeMeeting()
        try store.confirmNotice()
        let app = AppModel(dictation: dictation, conversation: service, replies: AssistantReplies(link: rig.link),
                           meeting: MeetingModel(service: meeting, store: store, player: FakePlayer()),
                           route: AudioRoute(center: NotificationCenter(), read: { "Input: A. Output: B." }), language: "German")
        app.dictation.start()
        try await until { dictation.stream.starts == 1 }
        dictation.stream.send(.microphone(isOpen: true))
        dictation.stream.send(.text("call me"))
        try await until { app.dictation.text == "call me" }
        await app.dictation.stop()
        app.meeting.start()
        try await until { meeting.stream.starts == 1 }
        meeting.stream.send(.opened)
        try await until { app.meeting.microphone.state == .open }
        #expect(app.notices.isEmpty)
        await app.meeting.stop()
    }
}
