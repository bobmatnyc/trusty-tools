import Foundation
import os
import Testing
import TrustyVoiceKit
@testable import ConversationTester
@testable import VoiceMacCore

/// A conversation without sound. The test sends its events.
private final class FakeTalk: Talk, @unchecked Sendable {
    private struct State {
        var output: AsyncStream<ConversationEvent>.Continuation?
        var calls: [String] = []
        var texts: [String] = []
        var holdsStart = false, holdsClose = false
        var speaker = VoiceOutput()
        var refusal: ConversationError?
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    let echo: EchoHandling
    init(echo: EchoHandling) { self.echo = echo }

    var calls: [String] { state.withLock { $0.calls } }
    /// Everything that was read, with the small sounds.
    var texts: [String] { state.withLock { $0.texts } }

    func send(_ events: ConversationEvent...) { for event in events { state.withLock { $0.output }?.yield(event) } }
    func end(_ outcome: ConversationOutcome = ConversationOutcome()) {
        send(.ended(outcome))
        state.withLock { $0.output }?.finish()
    }

    /// While held, `start` or `waitUntilClosed` does not go on.
    func holdStart(_ isHeld: Bool) { state.withLock { $0.holdsStart = isHeld } }
    func holdClose(_ isHeld: Bool) { state.withLock { $0.holdsClose = isHeld } }

    var output: VoiceOutput { state.withLock { $0.speaker } }
    func setOutput(_ output: VoiceOutput) { state.withLock { $0.speaker = output } }
    func refuse(_ error: ConversationError?) { state.withLock { $0.refusal = error } }

    func start() async throws -> AsyncStream<ConversationEvent> {
        while state.withLock({ $0.holdsStart }) { try? await Task.sleep(for: .milliseconds(1)) }
        let (stream, output) = AsyncStream.makeStream(of: ConversationEvent.self)
        state.withLock { $0.calls.append("start"); $0.output = output }
        return stream
    }
    func read(_ pieces: [SpokenPiece]) async throws {
        state.withLock { $0.calls.append("read"); $0.texts.append(pieces.map(\.text).joined(separator: " ")) }
        if let refusal = state.withLock({ $0.refusal }) { throw refusal }
    }
    func stopReading() async { state.withLock { $0.calls.append("stopReading") } }
    func stop() async { state.withLock { $0.calls.append("stop") } }
    func waitUntilClosed() async {
        while state.withLock({ $0.holdsClose }) { try? await Task.sleep(for: .milliseconds(1)) }
    }
}

@MainActor private final class Rig {
    let desk = MicrophoneDesk()
    private(set) var talks: [FakeTalk] = []
    private(set) var clipboard: String?
    private(set) var model: ConversationTesterModel!
    var talk: FakeTalk { talks[talks.count - 1] }

    init(numbers: [UInt64] = []) {
        let plan = ReadingPlan(isEnglish: true, random: FixedNumbers(numbers: numbers))
        model = ConversationTesterModel(desk: desk, locale: Locale(identifier: "en_US"), plan: plan, copy: { [unowned self] text, done in
            clipboard = text
            done()
        }) { [unowned self] _, echo in
            let talk = FakeTalk(echo: echo)
            talks.append(talk)
            return talk
        }
    }

    func wait(_ place: SourceLocation = #_sourceLocation, _ isTrue: @MainActor () -> Bool) async {
        for _ in 0..<3_000 {
            if isTrue() { return }
            try? await Task.sleep(for: .milliseconds(1))
        }
        Issue.record("It did not happen.", sourceLocation: place)
    }

    func begin(_ echo: EchoHandling = .systemRemoval) async {
        model.start(echo)
        await wait { self.talk.calls.first == "start" }
        talk.send(.microphone(isOpen: true), .listening)
        await wait { self.model.phase == .listening }
    }

    /// The user says something, and the pause after it ends the turn.
    func say(_ text: String) async {
        let count = model.lines.count
        talk.send(.text(text), .turn(VoiceTurn(text: text)))
        await wait { self.model.lines.count == count + 1 }
    }

    /// Everything that was sent before has arrived.
    func arrived() async {
        talk.send(.text("mark"))
        await wait { self.model.heard == "mark" }
    }
}

@MainActor struct ConversationTesterModelTests {
    @Test func aNewTesterLeavesTheMicrophoneAlone() {
        let rig = Rig()
        #expect(rig.desk.holder == nil && rig.talks.isEmpty && rig.model.phase == .idle && !rig.model.canSend)
    }

    @Test func aTurnIsReadBackWithTheSameWords() async {
        let rig = Rig()
        await rig.begin()
        #expect(rig.desk.holder == .conversation)
        await rig.say("the weather is nice today")
        await rig.wait { rig.talk.texts == ["the weather is nice today"] }
        rig.talk.send(.speaking)
        await rig.wait { rig.model.phase == .reading }
        rig.talk.send(.replyEnded(ReplyOutcome(end: .finished)), .listening)
        await rig.wait { rig.model.phase == .listening && !rig.model.isReading }
        #expect(rig.model.lines.map(\.text) == ["the weather is nice today"])
    }

    @Test func aSmallSoundIsHeardAndNeverWritten() async {
        let rig = Rig(numbers: [0, 1, 0])
        await rig.begin()
        await rig.say("the weather is nice today")
        await rig.wait { rig.talk.texts == ["Right. the weather is nice today"] }
        #expect(rig.model.lines.map(\.text) == ["the weather is nice today"])
        let quiet = Rig(numbers: [0, 1, 0])
        quiet.model.hasSounds = false
        await quiet.begin()
        await quiet.say("the weather is nice today")
        await quiet.wait { quiet.talk.texts == ["the weather is nice today"] }
    }

    /// The user goes on before the first turn is read.
    @Test func turnsAreReadOneAfterTheOther() async {
        let rig = Rig()
        await rig.begin()
        await rig.say("first")
        await rig.say("second")
        await rig.arrived()
        #expect(rig.talk.texts == ["first"])
        rig.talk.send(.replyEnded(ReplyOutcome(end: .finished)))
        await rig.wait { rig.talk.texts == ["first", "second"] }
    }

    @Test func anInterruptionDropsWhatWaitsAndIsReadItself() async {
        let rig = Rig()
        await rig.begin()
        await rig.say("first")
        await rig.say("second")
        rig.talk.send(.speaking, .replyPaused)
        await rig.wait { rig.model.phase == .paused }
        rig.talk.send(.replyEnded(ReplyOutcome(end: .interruptedByUser)), .listening)
        await rig.wait { rig.model.phase == .listening }
        #expect(rig.model.note == "1 more text is not read aloud.")
        await rig.say("no wait")
        await rig.wait { rig.talk.texts == ["first", "no wait"] }
    }

    @Test func aTypedTextEndsTheReadingAndComesNext() async {
        let rig = Rig()
        await rig.begin()
        let isBlankSent = rig.model.send("  \n")
        #expect(isBlankSent == false)
        await rig.say("first")
        await rig.say("second")
        await rig.wait { rig.talk.texts == ["first"] }
        let isSent = rig.model.send(" typed text ")
        #expect(isSent == true)
        await rig.wait { rig.talk.calls == ["start", "read", "stopReading"] }
        rig.talk.send(.replyEnded(ReplyOutcome(end: .stopped)), .listening)
        await rig.wait { rig.talk.texts == ["first", "typed text"] }
        #expect(rig.model.lines.last == ConversationLine(id: 2, text: "typed text", isTyped: true))
    }

    @Test func theButtonEndsOnlyTheReading() async {
        let rig = Rig()
        await rig.begin()
        await rig.say("first")
        await rig.say("second")
        await rig.wait { rig.talk.texts == ["first"] }
        rig.model.interrupt()
        await rig.wait { rig.talk.calls == ["start", "read", "stopReading"] }
        rig.talk.send(.replyEnded(ReplyOutcome(end: .stopped)))
        await rig.arrived()
        #expect(rig.talk.texts == ["first"] && rig.model.phase == .listening && rig.desk.holder == .conversation)
    }

    // MARK: Nobody could hear it

    private func unheard(_ reason: UnheardReply) -> ConversationEvent {
        .replyEnded(ReplyOutcome(end: .playbackFailed(.init(reason)), unheard: reason))
    }

    @Test func tryAgainReadsTheSameTextAndAddsNothing() async {
        let rig = Rig(numbers: [0, 1, 0]) // With a small sound, which must not change.
        await rig.begin()
        await rig.say("the weather is nice today")
        await rig.say("second")
        await rig.wait { rig.talk.texts.count == 1 }
        #expect(!rig.model.canTryAgain)
        rig.talk.send(unheard(.muted("Desk Speaker")), .listening)
        await rig.wait { rig.model.canTryAgain }
        #expect(rig.model.note == "Desk Speaker is muted. Unmute it, then press Try Again. 1 more text is waiting behind it.")
        await rig.arrived()
        #expect(rig.talk.texts.count == 1, "nothing is read into a muted speaker")
        rig.model.tryAgain()
        rig.model.tryAgain()
        await rig.wait { rig.talk.texts.count == 2 }
        #expect(rig.talk.texts[1] == rig.talk.texts[0] && rig.model.note == nil && !rig.model.canTryAgain)
        rig.talk.send(.speaking, .replyEnded(ReplyOutcome(end: .finished)), .listening)
        await rig.wait { rig.talk.texts.count == 3 }
        #expect(rig.talk.texts[2] == "second")
        #expect(rig.model.lines.map(\.text) == ["the weather is nice today", "second"])
    }

    @Test func eachReasonIsShown() async {
        let name = "Desk Speaker"
        for reason in [UnheardReply.volumeZero(name), .noOutput(name), .noOutput(nil), .noSound(name), .notPlayed(name)] {
            let rig = Rig()
            await rig.begin()
            await rig.say("first")
            await rig.wait { rig.talk.texts.count == 1 }
            rig.talk.send(unheard(reason))
            await rig.wait { rig.model.canTryAgain }
            #expect(rig.model.note?.hasPrefix(reason.localizedDescription) == true)
        }
    }

    @Test func aNewTextTakesThePlaceOfTheFailedOne() async {
        let rig = Rig()
        await rig.begin()
        await rig.say("first")
        await rig.wait { rig.talk.texts == ["first"] }
        rig.talk.send(unheard(.muted(nil)))
        await rig.wait { rig.model.canTryAgain }
        await rig.say("second")
        await rig.wait { rig.talk.texts == ["first", "second"] }
        #expect(!rig.model.canTryAgain)
    }

    @Test func aRefusedReadingIsShown() async {
        let rig = Rig()
        await rig.begin()
        rig.talk.refuse(.replyInProgress)
        await rig.say("first")
        await rig.wait { rig.model.canTryAgain }
        #expect(rig.model.note?.contains("not read") == true)
    }

    @Test func aMutedSpeakerIsNamedAtTheStart() async {
        let rig = Rig()
        rig.model.start()
        await rig.wait { rig.talk.calls == ["start"] }
        rig.talk.setOutput(VoiceOutput(name: "Desk Speaker", isPresent: true, isMuted: true))
        rig.talk.send(.microphone(isOpen: true), .listening)
        await rig.wait { rig.model.phase == .listening }
        #expect(rig.model.note == "Desk Speaker is muted. You could not hear the app now.")
        rig.talk.send(.speaking)
        await rig.wait { rig.model.phase == .reading }
        #expect(rig.model.note == nil)
    }

    /// Without this the app would answer itself for ever.
    @Test func aTurnThatRepeatsTheReadingIsNotReadAgain() async {
        let rig = Rig()
        await rig.begin()
        await rig.say("the weather is nice today")
        await rig.wait { rig.talk.texts.count == 1 }
        rig.talk.send(.replyEnded(ReplyOutcome(end: .finished)), .turn(VoiceTurn(text: "whether is nice today", mayBeEcho: true)))
        await rig.wait { rig.model.lines.count == 2 }
        await rig.arrived()
        #expect(rig.talk.texts.count == 1 && rig.model.lines[1].isOwnVoice)
        // The same words without the mark, and other words with it, are the user's.
        await rig.say("the weather is nice today")
        await rig.wait { rig.talk.texts.count == 2 }
        rig.talk.send(.replyEnded(ReplyOutcome(end: .finished)), .turn(VoiceTurn(text: "please say more", mayBeEcho: true)))
        await rig.wait { rig.talk.texts.last == "please say more" }
        #expect(rig.model.lines.map(\.isOwnVoice) == [false, true, false, false])
    }

    @Test func withoutEchoRemovalTheUserChooses() async {
        let cause = DictationError.Cause(CocoaError(.featureUnsupported))
        for error in [ConversationError.voiceProcessingUnavailable(cause), .listening(.noAudio)] {
            let rig = Rig()
            rig.model.start()
            await rig.wait { rig.talk.calls == ["start"] }
            #expect(rig.talk.echo == .systemRemoval)
            rig.talk.end(ConversationOutcome(error: error))
            await rig.wait { rig.model.phase == .idle }
            #expect(rig.model.needsEchoChoice && rig.model.note != nil && rig.desk.holder == nil && rig.talks.count == 1)
            await rig.begin(.noInterruption)
            #expect(rig.talk.echo == .noInterruption && !rig.model.needsEchoChoice && rig.model.note == nil)
            rig.talk.end(ConversationOutcome(error: .listening(.noAudio)))
            await rig.wait { rig.model.phase == .idle }
            #expect(!rig.model.needsEchoChoice, "nothing left to choose")
        }
    }

    /// The shortcut, a closed or covered Full, sleep and quit.
    @Test(arguments: [TesterEnd.shortcut, .fullClosed, .fullAway, .asleep, .quit])
    func everyEndOfTheDeskStopsTheConversation(why: TesterEnd) async {
        let rig = Rig()
        await rig.begin()
        await rig.say("first")
        await rig.wait { rig.talk.texts == ["first"] }
        rig.desk.askToEnd(why)
        rig.desk.askToEnd(why)
        #expect(rig.model.phase == .stopping && (rig.model.note == nil) == (why == .quit))
        await rig.wait { rig.talk.calls.last == "stop" }
        #expect(rig.desk.holder == .conversation, "the microphone is still closing")
        rig.talk.send(.replyEnded(ReplyOutcome(end: .conversationEnded)), .turn(VoiceTurn(text: "half a", isComplete: false)))
        rig.talk.end()
        await rig.wait { rig.model.phase == .idle }
        #expect(rig.desk.holder == nil && rig.talk.calls.filter { $0 == "stop" }.count == 1)
        #expect(rig.model.lines.map(\.text) == ["first", "half a"] && rig.talk.texts == ["first"])
    }

    /// The kit ends a conversation after two seconds, and the microphone can close later.
    @Test func aLateClosedMicrophoneIsGivenBackThen() async {
        let rig = Rig()
        await rig.begin()
        rig.talk.holdClose(true)
        rig.model.stop()
        rig.talk.end(ConversationOutcome(releaseError: .listening(.microphoneDidNotStop)))
        await rig.wait { rig.model.note?.contains("still closing") == true }
        #expect(rig.desk.holder == .conversation && rig.model.phase == .stopping)
        rig.model.start()
        #expect(rig.talks.count == 1)
        rig.talk.holdClose(false)
        await rig.wait { rig.model.phase == .idle }
        #expect(rig.desk.holder == nil && rig.model.note == nil)
        await rig.begin()
        #expect(rig.talks.count == 2)
    }

    /// An opening that hangs ends with both: no echo removal, and a microphone that closes late.
    @Test func theEchoChoiceWorksAfterALateClose() async {
        let rig = Rig()
        rig.model.start()
        rig.talk.holdClose(true)
        await rig.wait { rig.talk.calls == ["start"] }
        rig.talk.end(ConversationOutcome(error: .listening(.microphoneDidNotStart), releaseError: .listening(.microphoneDidNotStop)))
        await rig.wait { rig.model.note?.contains("still closing") == true }
        rig.talk.holdClose(false)
        await rig.wait { rig.model.phase == .idle }
        #expect(rig.model.needsEchoChoice && rig.model.note?.contains("echo removal") == true && rig.desk.holder == nil)
        await rig.begin(.headphones)
        #expect(rig.talk.echo == .headphones)
    }

    /// Without the second stop the microphone would open after the stop and stay open.
    @Test func aStopBeforeTheStartIsNotLost() async {
        let rig = Rig()
        rig.model.start()
        rig.talk.holdStart(true)
        rig.model.stop()
        await rig.wait { rig.talk.calls == ["stop"] }
        rig.talk.holdStart(false)
        await rig.wait { rig.talk.calls == ["stop", "start", "stop"] }
        #expect(rig.desk.holder == .conversation)
        rig.talk.end()
        await rig.wait { rig.model.phase == .idle }
        #expect(rig.desk.holder == nil)
    }

    @Test func aUsedMicrophoneStartsNothing() {
        let rig = Rig()
        let isTaken = rig.desk.take(.meeting) { _ in }
        #expect(isTaken == true)
        rig.model.start()
        #expect(rig.model.phase == .idle && rig.talks.isEmpty && rig.model.note?.contains("meeting") == true)
        rig.desk.giveBack(.meeting)
        rig.desk.isDictating = { true }
        rig.model.start()
        #expect(rig.talks.isEmpty && rig.model.note?.contains("dictation") == true)
    }

    @Test func aTextCanBeCopiedAndIsGoneWithTheNextStart() async {
        let rig = Rig()
        await rig.begin()
        await rig.say("first")
        rig.model.copy(rig.model.lines[0])
        #expect(rig.clipboard == "first" && rig.model.copiedID == rig.model.lines[0].id)
        rig.model.stop()
        rig.talk.end()
        await rig.wait { rig.model.phase == .idle }
        #expect(rig.model.lines.count == 1)
        await rig.begin()
        #expect(rig.model.lines.isEmpty && rig.model.copiedID == nil && rig.talks.count == 2)
    }
}
