import AVFAudio
import Foundation
import os
import Testing
@testable import TrustyVoiceKit

@Suite(.timeLimit(.minutes(1)))
struct VoiceConversationTests {
    let recognizer = FakeRecognizer()
    let audio = FakeVoiceAudio()
    let clock = ManualClock()

    private func make() -> VoiceConversation {
        VoiceConversation(recognizer: recognizer, speech: FakeSpeech(), audio: audio, clock: clock)
    }

    /// Reads up to and including the first event for which `isLast` is true.
    private func read(_ events: inout AsyncStream<ConversationEvent>.Iterator,
                      until isLast: (ConversationEvent) -> Bool) async -> [ConversationEvent] {
        var read: [ConversationEvent] = []
        while let event = await events.next() {
            if event.microphone != nil { continue } // See `MicrophoneReportTests`.
            read.append(event)
            if isLast(event) { break }
        }
        return read
    }

    private func isEnd(_ event: ConversationEvent) -> Bool {
        if case .ended = event { true } else { false }
    }
    private func isReplyEnd(_ event: ConversationEvent) -> Bool {
        if case .replyEnded = event { true } else { false }
    }

    @Test func nothingHappensBeforeTheStart() async {
        let conversation = make()
        #expect(await conversation.stop() == nil)
        await conversation.stopReply()
        #expect(audio.asked == 0)
        #expect(audio.starts == 0)
        #expect(recognizer.asked == 0)
        _ = VoiceConversation(recognizer: recognizer, speech: AppleSpeechSource(locale: Locale(identifier: "en-US")))
        #expect(recognizer.asked == 0)
    }

    @Test func callsWithoutAConversationAreRefused() async throws {
        let conversation = make()
        await #expect(throws: ConversationError.notRunning) { try await conversation.speak("Hello.") }
        audio.holdsAudio = true
        var events = try await conversation.start().makeAsyncIterator()
        await #expect(throws: ConversationError.alreadyRunning) { _ = try await conversation.start() }
        _ = await read(&events) { $0 == .listening }
        try await conversation.speak("Hello.")
        await #expect(throws: ConversationError.replyInProgress) { try await conversation.speak("Again.") }
        await conversation.stop()
    }

    @Test func manyTurnsFollowOneStart() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        for (number, words) in ["one", "two", "three"].enumerated() {
            while recognizer.requests.count <= number { await Task.yield() }
            let request = recognizer.requests[number]
            request.say(words)
            _ = await read(&events) { $0 == .text(words) }
            clock.advance(by: .milliseconds(1_350))
            while !request.ended { await Task.yield() }
            request.send(.ended)
            let turn = VoiceTurn(text: words, mayBeEcho: false, repeatsReply: false, isComplete: true)
            let received = await read(&events) { $0 == .turn(turn) }
            #expect(received == [.turn(turn)])
        }
        #expect(audio.starts == 1)
        await conversation.stop()
    }

    @Test func theSilenceOfTheAppReachesTheConversation() async throws {
        #expect(VoiceConversation.defaultTurnSilence == .milliseconds(1_350))
        let conversation = VoiceConversation(recognizer: recognizer, speech: FakeSpeech(), audio: audio, clock: clock,
                                             turnSilence: .milliseconds(500))
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recognizer.lastRequest.say("one")
        _ = await read(&events) { $0 == .text("one") }
        clock.advance(by: .milliseconds(500))
        while !recognizer.requests[0].ended { await Task.yield() }
        await conversation.stop()
    }

    @Test func aReplyIsSpokenInOrderAndListeningReturns() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        try await conversation.speak("One. This will fail. Three!")
        let spoken = await read(&events, until: isReplyEnd)
        #expect(spoken == [.speaking,
                           .replyPartFailed(.init(text: "This will fail.", reason: .failed(.init(Refusal())))),
                           .replyEnded(.init(end: .finished, failedParts: 1))])
        #expect(audio.played == [4, 6])
        let next = await events.next()
        #expect(next == .listening)
        await conversation.stop()
    }

    @Test func stopReplyListensAtOnce() async throws {
        audio.holdsAudio = true
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        // The app never finishes this reply.
        let (parts, writer) = AsyncStream.makeStream(of: String.self)
        writer.yield("One.")
        try await conversation.speak(parts)
        _ = await read(&events) { $0 == .speaking }
        await conversation.stopReply()
        let received = await read(&events) { $0 == .listening }
        #expect(received == [.replyEnded(.init(end: .stopped, failedParts: 0)), .listening])
        while audio.playerStops == 0 { await Task.yield() }
        await conversation.stop()
    }

    @Test func aPlayerThatRefusesEndsTheReply() async throws {
        audio.playFailure = PlaybackError.notRunning
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        try await conversation.speak("One.")
        let received = await read(&events, until: isReplyEnd)
        #expect(received.last == .replyEnded(.init(end: .playbackFailed(.init(PlaybackError.notRunning)), failedParts: 0)))
        await conversation.stop()
    }

    @Test func aLostDeviceEndsTheRunBeforeTheOutcome() async throws {
        let gate = Gate()
        audio.onStop = { await gate.wait() }
        let conversation = make()
        #expect(await !conversation.isRunning)
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        #expect(await conversation.isRunning)
        audio.send(.failed(DictationError.audioDeviceDisconnected))
        while audio.stops == 0 { await Task.yield() }
        #expect(await !conversation.isRunning, "the audio is still closing")
        gate.open()
        let received = await read(&events, until: isEnd)
        #expect(received == [.ended(.init(error: .listening(.audioDeviceDisconnected), releaseError: nil))])
        #expect(await !conversation.isRunning)
    }

    @Test func anInterruptionEndsEverythingAndAllowsAnotherStart() async throws {
        audio.holdsAudio = true
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        try await conversation.speak("One.")
        _ = await read(&events) { $0 == .speaking }
        audio.send(.failed(DictationError.interrupted))
        let received = await read(&events, until: isEnd)
        #expect(received == [.replyEnded(.init(end: .conversationEnded, failedParts: 0)),
                    .ended(.init(error: .listening(.interrupted), releaseError: nil))])
        #expect(!audio.isOpen)
        #expect(audio.playerStops == 1)

        var again = try await conversation.start().makeAsyncIterator()
        let first = await read(&again) { $0 == .listening }
        #expect(first == [.listening])
        await conversation.stop()
    }

    @Test func stopKeepsTheWordsSoFar() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        recognizer.requests.last?.say("call the")
        _ = await read(&events) { $0 == .text("call the") }
        async let first = conversation.stop()
        async let second = conversation.stop()
        let outcomes = await [first, second]
        // One of the calls may come after the end; then it has nothing to return.
        #expect(outcomes.contains(ConversationOutcome(error: nil, releaseError: nil)))
        let turn = VoiceTurn(text: "call the", mayBeEcho: false, repeatsReply: false, isComplete: false)
        let received = await read(&events, until: isEnd)
        #expect(received == [.turn(turn), .ended(.init(error: nil, releaseError: nil))])
        #expect(!audio.isOpen)
    }

    @Test func stopDuringThePermissionQuestionReturns() async throws {
        let conversation = make()
        audio.access = {
            #expect(await conversation.stop() == ConversationOutcome(error: nil, releaseError: nil))
            return true
        }
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events, until: isEnd)
        for _ in 0..<1_000 { await Task.yield() }
        #expect(audio.starts == 0)
        #expect(recognizer.asked == 0)
    }

    @Test func aCancelledReaderClosesEverything() async throws {
        let conversation = make()
        let stream = try await conversation.start()
        let reader = Task { for await _ in stream {} }
        while !audio.isOpen { await Task.yield() }
        reader.cancel()
        while audio.stops == 0 { await Task.yield() }
        #expect(await conversation.stop() == ConversationOutcome(error: nil, releaseError: nil))
        #expect(await conversation.stop() == nil)
    }

    @Test func stopAfterACancelledReaderWaitsAndReportsTheRelease() async throws {
        audio.releaseFailure = Refusal()
        let conversation = make()
        let stream = try await conversation.start()
        let reader = Task { for await _ in stream {} }
        while !audio.isOpen { await Task.yield() }
        reader.cancel()
        while audio.stops == 0 { await Task.yield() }
        let outcome = await conversation.stop()
        #expect(outcome == ConversationOutcome(error: nil, releaseError: .listening(.audioFailed(.init(Refusal())))))
        #expect(!audio.isOpen)
    }

    @Test func aStartAfterACancelledReaderDiscardsItsOutcome() async throws {
        audio.releaseFailure = Refusal()
        let conversation = make()
        let stream = try await conversation.start()
        let reader = Task { for await _ in stream {} }
        while !audio.isOpen { await Task.yield() }
        reader.cancel()
        while audio.stops == 0 { await Task.yield() }
        audio.releaseFailure = nil
        var events = try await conversation.start().makeAsyncIterator()
        let first = await read(&events) { $0 == .listening }
        #expect(first == [.listening])
        #expect(await conversation.stop() == ConversationOutcome(error: nil, releaseError: nil))
        #expect(await conversation.stop() == nil)
    }

    @Test func stopDuringANewStartWaitsForTheEarlierMicrophone() async throws {
        let (gate, opener) = AsyncStream.makeStream(of: Void.self)
        audio.onStop = { for await _ in gate {} }
        let conversation = make()
        let stream = try await conversation.start()
        let reader = Task { for await _ in stream {} }
        while !audio.isOpen { await Task.yield() }
        reader.cancel()
        while audio.stops == 0 { await Task.yield() }

        // The permission question of the new start stays open.
        let (question, answer) = AsyncStream.makeStream(of: Void.self)
        audio.access = {
            for await _ in question {}
            return true
        }
        let next = try await conversation.start()
        while audio.asked == 1 { await Task.yield() }
        let isOpen = Task { [audio] in
            await conversation.stop()
            return audio.isOpen
        }
        for _ in 0..<1_000 { await Task.yield() }
        opener.finish()
        #expect(await isOpen.value == false)
        answer.finish()
        for await _ in next {}
    }

    /// The player waits for a microphone that restarts slowly.
    @Test func aBlockedPlayerDoesNotHoldStop() async throws {
        let blocked = DispatchSemaphore(value: 0)
        audio.holdsAudio = true
        audio.onStopPlayback = { _ = blocked.wait(timeout: .now() + 5) }
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        try await conversation.speak("One.")
        _ = await read(&events) { $0 == .speaking }
        async let stopped = conversation.stop()
        while audio.stops == 0 { await Task.yield() }
        clock.advance(by: .seconds(2))
        let outcome = await stopped
        #expect(outcome == ConversationOutcome(error: nil, releaseError: .listening(.microphoneDidNotStop)))
        #expect(audio.playerStops == 0, "it still waits")
        blocked.signal()
    }

    @Test func aMicrophoneThatClosesLateCanBeAwaited() async throws {
        let gate = Gate()
        audio.onStop = { await gate.wait() }
        let conversation = make()
        await conversation.waitUntilClosed() // Nothing has run, so it returns.
        var events = try await conversation.start().makeAsyncIterator()
        _ = await read(&events) { $0 == .listening }
        async let stopped = conversation.stop()
        while audio.stops == 0 { await Task.yield() }
        clock.advance(by: .seconds(2))
        let outcome = await stopped
        #expect(outcome == ConversationOutcome(error: nil, releaseError: .listening(.microphoneDidNotStop)))
        #expect(audio.isOpen, "the run is over, the microphone is not closed")
        let isOpen = Task { [audio] in
            await conversation.waitUntilClosed()
            return audio.isOpen
        }
        for _ in 0..<1_000 { await Task.yield() }
        gate.open()
        #expect(await isOpen.value == false)
    }

    private final class Holder: @unchecked Sendable { var conversation: VoiceConversation? }

    @Test func lettingGoOnThePlayersThreadStopsThePlayerElsewhere() async throws {
        let key = DispatchSpecificKey<Bool>()
        let callbacks = DispatchQueue(label: "player callbacks")
        callbacks.setSpecific(key: key, value: true)
        let wasOnCallbacks = OSAllocatedUnfairLock(initialState: false)
        audio.onStopPlayback = {
            if DispatchQueue.getSpecific(key: key) == true { wasOnCallbacks.withLock { $0 = true } }
        }
        let holder = Holder()
        holder.conversation = make()
        let stream = try await holder.conversation?.start()
        while !audio.isOpen { await Task.yield() }
        await withCheckedContinuation { continuation in
            callbacks.async {
                holder.conversation = nil
                continuation.resume()
            }
        }
        while audio.playerStops == 0 { await Task.yield() }
        #expect(!wasOnCallbacks.withLock { $0 })
        if let stream { for await _ in stream {} }
    }

    @Test func missingEchoCancellationReachesTheCaller() async throws {
        audio.startFailure = EngineVoiceAudio.startError(DictationError.interrupted, voiceProcessing: Refusal())
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        let received = await read(&events, until: isEnd)
        #expect(received == [.ended(.init(error: .voiceProcessingUnavailable(.init(Refusal())), releaseError: nil))])
        #expect(await conversation.stop() == nil)
    }

    // MARK: Parts that need no device

    @Test func anIdleEngineRefusesAudio() throws {
        let engine = VoiceEngine(policy: .appOwned, sampleRate: 24_000)
        #expect(throws: PlaybackError.notRunning) { try engine.play([0.5]) { _ in } }
        engine.pausePlayback()
        engine.resumePlayback()
        engine.stopPlayback()
        try engine.stop()
    }

    /// Only for `EchoHandling.noInterruption`.
    @Test func theMicrophoneIsSilentWhileAReplyPlays() {
        var mute = ReplyMute()
        // Before the first reply, in it, with its last sound still in the room, and after that; then once more.
        let steps = [(false, 1_000), (true, 2_000), (false, 2_499), (false, 2_500), (true, 3_000), (false, 3_100)]
        var states: [Bool] = []
        for (isPlaying, time) in steps { states.append(mute.isOn(isPlaying: isPlaying, at: .milliseconds(time))) }
        #expect(states == [false, true, true, false, true, true])
        let sound = buffer([0.5, -0.5, 0.5], rate: 16_000)
        VoiceEngine.silence(sound)
        #expect(sound.floatChannelData?[0][1] == 0 && sound.floatChannelData?[0][2] == 0)
    }

    @Test func conversationSessionUsesVoiceChat() {
        let session = AudioSessionPolicy.Configuration.conversation
        #expect(session.category == .playAndRecord)
        #expect(session.mode == .voiceChat)
    }

    @Test func synthesizerBuffersBecomeOneStream() async throws {
        let stream = SynthesisWriter.stream(sampleRate: 24_000, clock: clock, onEnd: {}) { writer in
            for _ in 0..<10 { writer.receive(buffer(Array(repeating: 0.5, count: 2_205), rate: 22_050)) }
            writer.receive(buffer([], rate: 22_050))
            writer.receive(buffer([], rate: 22_050)) // Some systems send the end twice.
        }
        var count = 0
        for try await samples in stream { count += samples.count }
        // A tenth of a second arrives ten times; the converter may round its edges.
        #expect(abs(count - 24_000) <= 32)
    }

    @Test func aSilentSynthesizerTimesOut() async {
        let ends = OSAllocatedUnfairLock(initialState: 0)
        let stream = SynthesisWriter.stream(sampleRate: 24_000, clock: clock, onEnd: { ends.withLock { $0 += 1 } }) { _ in }
        clock.advance(by: .seconds(10))
        await #expect(throws: SpeechSourceError.timedOut) { for try await _ in stream {} }
        #expect(ends.withLock { $0 } == 1)
    }

    // MARK: Privacy

    @Test func speechStaysOnTheDeviceUnlessTheAppAllowsServers() async throws {
        recognizer.supportsOnDevice = false
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        let received = await read(&events, until: isEnd)
        #expect(received == [.ended(.init(error: .listening(.onDeviceRecognitionUnavailable), releaseError: nil))])
        #expect(audio.starts == 0)

        let engine = FakeRecognizer()
        engine.supportsOnDevice = false
        let allowed = VoiceConversation(recognizer: engine, speech: FakeSpeech(), audio: FakeVoiceAudio(),
                                        clock: ManualClock(), allowsServerRecognition: true)
        var others = try await allowed.start().makeAsyncIterator()
        let first = await read(&others) { $0 == .listening }
        #expect(first == [.listening])
        #expect(!engine.isOnDeviceOnly)
        await allowed.stop()
    }
}
