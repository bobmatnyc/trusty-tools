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

    /// The app locks by a tap on another page, so nobody may still listen there. The Mac gets nothing.
    @Test(arguments: [false, true]) func aLockWhileNobodySpeaksClosesTheMicrophone(waits: Bool) async throws {
        defer { clean() }
        await rig.pair()
        try await listen(waits: waits)
        if !waits {
            service.stream.send(.text("half a turn"))
            try await until { model.liveText == "half a turn" }
        }
        let requests = rig.mac.requests.count
        rig.link.lock()
        #expect(try await soon { model.microphone.state == .closed })
        #expect(model.notices.map(\.text) == [ConversationModel.lockedText])
        #expect(model.drafts.map(\.text) == (waits ? [] : ["half a turn"]))
        #expect(rig.mac.requests.count == requests)
        #expect(!model.keepsScreenOn)
        // The next start unlocks, and the old lock does not end it.
        model.usesWakePhrase = false
        model.start()
        let hasStarted = try await soon { service.stream.starts == 2 }
        try #require(hasStarted)
        service.stream.send(.microphone(isOpen: true))
        try await Task.sleep(for: .milliseconds(200))
        #expect(model.microphone.state == .open)
        await model.stop()
    }

    /// The start has unlocked the Mac, and the microphone has not opened yet.
    @Test func aLockWhileTheMicrophoneOpensClosesIt() async throws {
        defer { clean() }
        await rig.pair()
        tap(waits: false)
        try await until { service.stream.starts == 1 }
        #expect(model.microphone.state == .opening)
        rig.link.lock()
        #expect(try await soon { model.microphone.state == .closed })
        #expect(service.stream.stops > 0)
        #expect(model.notices.map(\.text) == [ConversationModel.lockedText])
        await model.stop()
    }

    /// As `TrustyVoiceApp` does it: the lock comes first. The user locked nothing, so no message says so.
    @Test(arguments: [false, true]) func leavingTheAppDoesNotTellOfALock(waits: Bool) async throws {
        defer { clean() }
        await rig.pair()
        try await listen(waits: waits)
        rig.link.leaveScreen(holding: FakeBackgroundTime())
        await Task { await model.leaveScreen() }.value
        try await Task.sleep(for: .milliseconds(100))
        #expect(rig.link.phase == .locked)
        #expect(model.microphone.state == .closed)
        #expect(model.notices.map(\.text) == (waits ? ["The app left the screen, so it no longer waits for “\(ConversationModel.wakePhrase.title)”."] : []))
    }

    /// The Mac has the turn. The one message is about that turn.
    @Test func aLockDuringATurnClosesTheMicrophoneAndKeepsTheTurn() async throws {
        defer { clean() }
        await rig.pair()
        rig.mac[FakeMac.streamPath] = .silence
        try await listen(waits: false)
        service.stream.send(.turn(VoiceTurn(text: "one")))
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        rig.link.lock()
        #expect(try await soon { model.microphone.state == .closed && !model.drafts.isEmpty })
        #expect(model.drafts.map(\.wasSent) == [true])
        #expect(model.notices.map(\.text) == [LinkError.noAnswer.localizedDescription])
        #expect(service.spoken.isEmpty)
        await model.stop()
    }

    /// Whichever voice the user chose: a start and a card give the reason and the way to pair, and no voice speaks.
    @Test(arguments: [true, false]) func noVoiceRepeatsTheWordsWithoutAMac(usesMarin: Bool) async throws {
        defer { clean() }
        let apple = FakeApple()
        let model = ConversationModel(service: service, replies: AssistantReplies(link: rig.link),
                                      voice: AnswerVoice(apple: apple, link: rig.link), defaults: defaults)
        model.marin.isOn = usesMarin
        model.start()
        #expect(try await soon { !model.notices.isEmpty })
        #expect(model.microphone.state == .closed)
        #expect(model.notices.map(\.text) == ["No Mac is paired, so Conversation does not listen. It needs your assistant on the Mac. Words without an answer stay here as cards."])
        model.drafts = [Draft(text: "say this")]
        await model.send(model.drafts[0].id)
        #expect(model.drafts.map(\.text) == ["say this"])
        for way in ["no Mac is paired", "Pair device", "Pair with your Mac"] { #expect(model.replyNotice.contains(way), "\(way)") }
        #expect(service.stream.starts == 0 && service.spoken.isEmpty && apple.spoken.isEmpty)
        #expect(rig.mac.requests.isEmpty)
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
