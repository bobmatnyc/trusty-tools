import Testing
@testable import TrustyVoiceKit

@Suite(.timeLimit(.minutes(1)))
struct VoiceSoundTests {
    /// Speaks 120 samples at 1000 Hz, so a piece of 50 ms has 50 samples.
    private struct ShortSpeech: SpeechSource {
        let sampleRate = 1_000.0
        func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
            AsyncThrowingStream { output in
                output.yield((0..<120).map { Float($0) })
                output.finish()
            }
        }
    }
    let audio = FakeVoiceAudio()

    private func make() -> VoiceConversation {
        VoiceConversation(recognizer: FakeRecognizer(), speech: ShortSpeech(), audio: audio, clock: ManualClock())
    }

    private func wait(_ events: inout AsyncStream<ConversationEvent>.Iterator, for last: (ConversationEvent) -> Bool) async {
        while let event = await events.next() { if last(event) { return } }
    }

    @Test func theUserIsShownInTheirTurn() async throws {
        let conversation = make()
        var sounds = conversation.sounds().makeAsyncIterator()
        var events = try await conversation.start().makeAsyncIterator()
        await wait(&events) { $0 == .listening }
        audio.send(.samples(sound(7)))
        // The first sound of the fake can come before the conversation listens.
        var shown = await sounds.next()
        if shown?.samples == sound(1) { shown = await sounds.next() }
        #expect(shown == VoiceSound(speaker: .user, samples: sound(7), sampleRate: 16_000))
        await conversation.stop()
    }

    @Test func theAssistantIsShownWhenItIsHeard() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        await wait(&events) { $0 == .listening }
        var sounds = conversation.sounds().makeAsyncIterator()
        try await conversation.speak("One.")
        await wait(&events) { if case .replyEnded = $0 { true } else { false } }
        #expect(audio.played == [50, 50, 20])
        for start in [0, 50, 100] {
            let samples = (start..<min(start + 50, 120)).map { Float($0) }
            let piece = await sounds.next()
            #expect(piece == VoiceSound(speaker: .assistant, samples: samples, sampleRate: 1_000))
        }
        await conversation.stop()
    }

    /// While a reply plays, the microphone hears the room, and that is not the user's turn.
    @Test func whoIsShownFollowsTheConversation() throws {
        let rig = ConversationRig()
        #expect(rig.core.speaker == nil, "nobody before the microphone is open")
        rig.listen()
        #expect(rig.core.speaker == .user)
        try rig.startReply("One.")
        #expect(rig.core.speaker == .assistant)
        rig.move(to: 1)
        for _ in 0..<2 { rig.hear(3) }
        #expect(rig.events.last == .replyPaused)
        #expect(rig.core.speaker == .user, "the interruption is seen at once")
        rig.perform { $0.stop(at: rig.now) }
        #expect(rig.core.speaker == nil)
    }

    @Test func withoutAReaderThePlayerGetsTheWholePiece() async throws {
        let conversation = make()
        var events = try await conversation.start().makeAsyncIterator()
        await wait(&events) { $0 == .listening }
        try await conversation.speak("One.")
        await wait(&events) { if case .replyEnded = $0 { true } else { false } }
        #expect(audio.played == [120])
        await conversation.stop()
    }

    @Test func aSlowReaderLosesTheOldestSound() async {
        let feed = SoundFeed()
        feed.show(.user, [99], rate: 1)
        var sounds = feed.open().makeAsyncIterator()
        for number in 0..<20 { feed.show(.user, [Float(number)], rate: 1) }
        let oldest = await sounds.next()
        #expect(oldest?.samples == [Float(20 - SoundFeed.limit)])
    }

    @Test func aSecondReaderReplacesTheFirst() async {
        let feed = SoundFeed()
        var first = feed.open().makeAsyncIterator(), second = feed.open().makeAsyncIterator()
        feed.show(.assistant, [1], rate: 1)
        let nothing = await first.next(), one = await second.next()
        #expect(nothing == nil)
        #expect(one?.samples == [1])
    }
}
