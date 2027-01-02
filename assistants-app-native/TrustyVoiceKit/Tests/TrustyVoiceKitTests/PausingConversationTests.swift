import Foundation
import os
import Testing
@testable import TrustyVoiceKit

/// Says who records, without a system.
final class FakeRecorders: RecorderWatch {
    private let answer = OSAllocatedUnfairLock<Result<OtherRecorder?, any Error>>(initialState: .success(nil))
    func set(_ name: String?) { answer.withLock { $0 = .success(name.map { OtherRecorder(name: $0) }) } }
    func fail() { answer.withLock { $0 = .failure(Refusal()) } }
    func recorder() async throws -> OtherRecorder? { try answer.withLock { $0 }.get() }
}

@Suite(.timeLimit(.minutes(1)))
struct PausingConversationTests {
    let recognizer = FakeRecognizer()
    let audio = FakeVoiceAudio()
    let clock = ManualClock(), looks = ManualClock()
    let recorders = FakeRecorders()
    let other = ConversationEvent.paused(OtherRecorder(name: "Notes"))
    let unreadable = ConversationError.recordersUnreadable(.init(Refusal()))

    private func make() -> PausingConversation {
        PausingConversation(VoiceConversation(recognizer: recognizer, speech: FakeSpeech(), audio: audio, clock: clock),
                            recorders: recorders, clock: looks)
    }

    /// Reads up to and including the first event for which `isLast` is true.
    private func read(_ events: inout AsyncStream<ConversationEvent>.Iterator,
                      until isLast: (ConversationEvent) -> Bool) async -> [ConversationEvent] {
        var read: [ConversationEvent] = []
        while let event = await events.next() {
            read.append(event)
            if isLast(event) { break }
        }
        return read
    }

    private func isEnd(_ event: ConversationEvent) -> Bool {
        if case .ended = event { true } else { false }
    }
    private func look() { looks.advance(by: PausingConversation.interval) }

    /// The words of a dictation into another app are never a turn, neither whole nor in part.
    @Test func aDictationElsewhereClosesTheMicrophoneAndGivesNoTurn() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        let opening = await read(&events) { $0 == .listening }
        #expect(opening == [.microphone(isOpen: true), .listening])
        recognizer.lastRequest.say("for the other app")
        _ = await read(&events) { $0 == .text("for the other app") }
        recorders.set("Notes")
        look()
        let pause = await read(&events) { $0 == .microphone(isOpen: false) }
        #expect(pause == [other, .microphone(isOpen: false)])
        #expect(!audio.isOpen)
        look()
        recorders.set(nil)
        look()
        let after = await read(&events) { $0 == .listening }
        #expect(after == [.microphone(isOpen: true), .listening], "no turn, and the pause is reported once")
        #expect(audio.isOpen && audio.starts == 2)
        await conversation.stop()
        let last = await read(&events, until: isEnd).last
        #expect(last == .ended(ConversationOutcome()))
    }

    enum End: CaseIterable, Sendable { case lostDevice, silence }

    /// Says something and ends the turn. `before` runs after the words and before the end; no look comes between.
    private func speak(_ end: End, before: () -> Void) async throws
        -> (conversation: PausingConversation, events: AsyncStream<ConversationEvent>.Iterator) {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        let request = recognizer.lastRequest
        request.say("one")
        _ = await read(&events) { $0 == .text("one") }
        before()
        switch end {
        case .lostDevice: audio.send(.failed(DictationError.interrupted))
        case .silence:
            clock.advance(by: VoiceConversation.defaultTurnSilence)
            while !request.ended { await Task.yield() }
            request.send(.ended)
        }
        return (conversation, events)
    }

    /// The turn itself asks who records, for the words of a dictation and for those before it.
    @Test(arguments: End.allCases) func aTurnThatEndsBeforeTheNextLookIsNotHandedOut(end: End) async throws {
        let talk = try await speak(end) { recorders.set("Notes") }
        var events = talk.events
        let pause = await read(&events) { $0 == .microphone(isOpen: false) }
        #expect(pause == [other, .microphone(isOpen: false)])
        recorders.set(nil)
        look()
        let after = await read(&events) { $0 == .listening }
        #expect(after == [.microphone(isOpen: true), .listening])
        await talk.conversation.stop()
        let last = await read(&events, until: isEnd).last
        #expect(last == .ended(ConversationOutcome()))
    }

    @Test(arguments: End.allCases) func aTurnIsNotHandedOutWhenTheLookFails(end: End) async throws {
        let talk = try await speak(end) { recorders.fail() }
        var events = talk.events
        let received = await read(&events, until: isEnd)
        #expect(received == [.microphone(isOpen: false), .ended(ConversationOutcome(error: unreadable))])
    }

    @Test(arguments: End.allCases) func aTurnComesWhenNobodyElseRecords(end: End) async throws {
        let talk = try await speak(end) {}
        var events = talk.events
        let first = await events.next()
        #expect(first == .turn(VoiceTurn(text: "one", isComplete: end == .silence)))
        await talk.conversation.stop()
    }

    @Test func offInADictationHandsOutNothing() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recognizer.lastRequest.say("one")
        _ = await read(&events) { $0 == .text("one") }
        recorders.set("Notes")
        await conversation.stop()
        let received = await read(&events, until: isEnd)
        #expect(received == [.microphone(isOpen: false), .ended(ConversationOutcome())])
    }

    /// Two apps that pause for each other must not open and close their microphones in step.
    @Test func afterAPauseItWaitsBeforeItOpensAgain() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recorders.set("Notes")
        look()
        _ = await read(&events) { $0 == .microphone(isOpen: false) }
        recorders.set(nil)
        for _ in 0..<500 { await Task.yield() }
        #expect(audio.starts == 1)
        look()
        _ = await read(&events) { $0 == .listening }
        #expect(audio.starts == 2)
        await conversation.stop()
    }

    @Test func nothingOpensWhileAnotherAppRecordsAlready() async throws {
        recorders.set("Notes")
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        let first = await events.next()
        #expect(first == other)
        await #expect(throws: ConversationError.alreadyRunning) { _ = try await conversation.start() }
        await conversation.stop()
        let last = await events.next()
        #expect(last == .ended(ConversationOutcome()), "off ends a pause too")
        #expect(audio.asked == 0 && audio.starts == 0)
    }

    /// Else the voice of the assistant would be in the other recording.
    @Test func aReplyEndsWithThePauseAndNoneBeginsInIt() async throws {
        audio.holdsAudio = true
        let conversation = make()
        await #expect(throws: ConversationError.notRunning) { try await conversation.speak("One.") }
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        try await conversation.speak("One.")
        _ = await read(&events) { $0 == .speaking }
        recorders.set("Notes")
        look()
        let pause = await read(&events) { $0 == .microphone(isOpen: false) }
        #expect(pause == [other, .replyEnded(ReplyOutcome(end: .stopped)), .microphone(isOpen: false)])
        #expect(audio.playerStops > 0)
        await #expect(throws: ConversationError.anotherAppRecords) { try await conversation.speak("Two.") }
        await conversation.stop()
    }

    /// Unknown is never taken for nobody.
    @Test func whenTheSystemDoesNotSayTheConversationEndsWithAName() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recognizer.lastRequest.say("one")
        _ = await read(&events) { $0 == .text("one") }
        recorders.fail()
        look()
        let received = await read(&events, until: isEnd)
        #expect(received == [.microphone(isOpen: false), .ended(ConversationOutcome(error: unreadable))])
        #expect(!audio.isOpen)
        var again = try await conversation.start().makeAsyncIterator()
        let refused = await again.next()
        #expect(refused == .ended(ConversationOutcome(error: unreadable)))
        #expect(audio.starts == 1, "it does not open without an answer")
    }

    /// The other app can change the sound device before the next look.
    @Test func aDeviceLostToAnotherRecordingIsAPause() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recorders.set("Notes")
        audio.send(.failed(DictationError.interrupted))
        let pause = await read(&events) { $0 == other }
        #expect(pause.last == other)
        recorders.set(nil)
        look()
        _ = await read(&events) { $0 == .listening }
        // Without another recording the same loss is an end.
        audio.send(.failed(DictationError.interrupted))
        let last = await read(&events, until: isEnd).last
        #expect(last == .ended(ConversationOutcome(error: .listening(.interrupted))))
    }

    @Test func offInSuchAPauseIsNoError() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recorders.set("Notes")
        audio.send(.failed(DictationError.interrupted))
        _ = await read(&events) { $0 == other }
        await conversation.stop()
        let last = await read(&events, until: isEnd).last
        #expect(last == .ended(ConversationOutcome()))
    }

    @Test func aMicrophoneThatMayStillBeOpenIsNotOpenedAgain() async throws {
        audio.releaseFailure = Refusal()
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recorders.set("Notes")
        look()
        let last = await read(&events, until: isEnd).last
        guard case .ended(let outcome) = last else { Issue.record("no end"); return }
        #expect(outcome.releaseError != nil)
        #expect(audio.starts == 1)
    }

    @Test func aReaderThatIsGoneClosesTheMicrophone() async throws {
        let conversation = make(), events = try await conversation.start()
        let reader = Task { for await _ in events {} }
        while !audio.isOpen { await Task.yield() }
        reader.cancel()
        while audio.isOpen { await Task.yield() }
        #expect(audio.starts == 1)
    }
}

struct RecorderRuleTests {
    private struct Gone: Error {}
    private typealias Process = RecorderRule.Process

    private func other(_ processes: [Process]) throws -> pid_t? {
        try RecorderRule.other(than: 1, in: processes) { $0 is Gone }
    }

    @Test func onlyAnotherProcessThatRecordsCounts() throws {
        let quiet = Process(isRecording: { false }, pid: { 2 }), own = Process(isRecording: { true }, pid: { 1 })
        let gone = Process(isRecording: { throw Gone() }, pid: { 3 }), left = Process(isRecording: { true }, pid: { throw Gone() })
        #expect(try other([]) == nil)
        #expect(try other([quiet, own, gone, left]) == nil)
        #expect(try other([quiet, own, gone, left, Process(isRecording: { true }, pid: { 4 })]) == 4)
    }

    @Test func anyOtherFailureIsPassedOn() {
        #expect(throws: Refusal.self) { try other([Process(isRecording: { throw Refusal() }, pid: { 2 })]) }
        #expect(throws: Refusal.self) { try other([Process(isRecording: { true }, pid: { throw Refusal() })]) }
    }

    @Test(.timeLimit(.minutes(1))) func anAnswerThatDoesNotComeIsAnError() async throws {
        let queue = DispatchQueue(label: "test"), gate = DispatchSemaphore(value: 0)
        let five = try await Deadline.answer(within: .seconds(30), or: Refusal(), on: queue) { 5 }
        #expect(five == 5)
        await #expect(throws: Refusal.self) {
            try await Deadline.answer(within: .milliseconds(20), or: Refusal(), on: queue) { gate.wait() }
        }
        gate.signal()
    }
}
