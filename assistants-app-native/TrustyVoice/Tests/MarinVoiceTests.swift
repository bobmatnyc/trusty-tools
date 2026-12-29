import CryptoKit
import Foundation
import os
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

private let path = "/api/speech", preparePath = "/api/speech/prepare"

private struct Ended<Value: Sendable>: Sendable { var samples: [Float] = []; var value: Value }

/// Collects sound from any thread.
private final class Heard: Sendable {
    private let all = OSAllocatedUnfairLock(initialState: [Float]())
    var samples: [Float] { all.withLock { $0 } }
    func add(_ new: [Float]) { all.withLock { $0 += new } }
}

/// Reads one part to its end, as the package does.
private func read(_ stream: AsyncThrowingStream<[Float], any Error>) async -> Ended<(any Error)?> {
    var end = Ended<(any Error)?>(value: nil)
    do { for try await samples in stream { end.samples += samples } } catch { end.value = error }
    return end
}

/// The gateway's part of the voice, played by `FakeMac`. No key, no real Mac and no OpenAI.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct MarinClientTests {
    private static let ndjson = "application/x-ndjson"
    private func line(_ text: String) -> Data { Data((text + "\n").utf8) }
    private func sound(_ bytes: [UInt8]) -> Data { line(#"{"audio":"\#(Data(bytes).base64EncodedString())"}"#) }
    private var done: Data { line(#"{"done":true}"#) }

    private func speak(_ rig: Rig, _ text: String = "Hello.") async -> Ended<(any Error)?> {
        let heard = Heard()
        do {
            try await rig.link.speak(text) { heard.add($0) }
            return Ended(samples: heard.samples, value: nil)
        } catch { return Ended(samples: heard.samples, value: error) }
    }

    @Test func theRequestIsSignedAndHoldsOnlyTheAnswer() async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .pieces(Self.ndjson, [sound([0, 64]), done], ends: true)
        rig.mac[preparePath] = .json(204, "")
        await rig.link.warmVoice()
        let end = await speak(rig, "Ann/Ben: 5 “letters”.")
        #expect(end.value == nil)
        #expect(end.samples == [0.5])
        let requests = rig.mac.requests.filter { $0.path.hasPrefix(path) }
        #expect(requests.map(\.path) == [preparePath, path])
        #expect(requests.map(\.method) == ["POST", "POST"])
        #expect(requests.first?.body.isEmpty == true)
        let spoken = try #require(requests.last)
        #expect(try JSONDecoder().decode([String: String].self, from: spoken.body) == ["text": "Ann/Ben: 5 “letters”."])
        let mac = try #require(rig.keychain.mac)
        let bytes = try #require(Data(base64Encoded: mac.publicKey))
        let key = try P256.Signing.PublicKey(x963Representation: bytes)
        for request in requests {
            #expect(request.headers["X-TA-Session"] == FakeMac.handle)
            let nonce = try #require(request.headers["X-TA-Nonce"])
            let digest = SHA256.hash(data: request.body).map { String(format: "%02x", $0) }.joined()
            let text = ["ta-request-v1", FakeMac.handle, nonce, "POST", request.path, digest].joined(separator: "\n")
            let proof = try #require(request.headers["X-TA-Signature"].flatMap { Data(base64Encoded: $0) })
            let signature = try P256.Signing.ECDSASignature(derRepresentation: proof)
            #expect(key.isValidSignature(signature, for: Data(text.utf8)))
        }
    }

    /// One sample is cut between two frames, and the network cuts lines and base64 groups anywhere.
    @Test(arguments: [1, 7, 1_000]) func framesBecomeSamplesWhereverTheyAreCut(size: Int) async throws {
        let rig = try await Rig.paired()
        let all = sound([0, 64, 0]) + line("") + sound([192, 255, 127, 0, 128]) + done
        let pieces = stride(from: 0, to: all.count, by: size).map { all.subdata(in: $0..<min($0 + size, all.count)) }
        rig.mac[path] = .pieces(Self.ndjson, pieces, ends: true)
        let end = await speak(rig)
        #expect(end.value == nil)
        #expect(end.samples == [0.5, -0.5, 32_767 / 32_768, -1])
    }

    enum Gap: CaseIterable { case error, skipped, noDone, noBase64, halfSample }

    @Test(arguments: Gap.allCases) func anEndThatIsNotWholeThrows(gap: Gap) async throws {
        let rig = try await Rig.paired()
        let rest: [Data] = switch gap {
        case .error: [line(#"{"error":"Marin left out part of this reply."}"#)]
        case .skipped: [line(#"{"skipped":1}"#), sound([0, 64]), done]
        case .noDone: []
        case .noBase64: [line(#"{"audio":"!"}"#), done]
        case .halfSample: [sound([1]), done]
        }
        rig.mac[path] = .pieces(Self.ndjson, [sound([0, 64])] + rest, ends: true)
        let end = await speak(rig)
        #expect(end.value != nil)
        #expect(end.samples == (gap == .skipped ? [0.5, 0.5] : [0.5]), "what came before stays")
        #expect(rig.mac.count(path) == 1)
        #expect(rig.link.phase == .ready)
    }

    @Test(arguments: [(413, MarinProblem.tooLong), (429, .busy), (503, .refused), (404, .refused)])
    func aRefusalSaysWhy(status: Int, problem: MarinProblem) async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .json(status, #"{"error":"no"}"#)
        let refused = await speak(rig)
        #expect(refused.value as? MarinProblem == problem)
        rig.mac[path] = .fail(.cannotConnectToHost)
        let lost = await speak(rig)
        #expect(lost.value.map { MarinProblem($0) } == .unreachable)
        #expect(rig.link.phase == .ready)
    }

    /// The Mac forgets its sessions when its gateway starts again.
    @Test func anEndedSessionAsksForTheUnlockAndSendsNothingMore() async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .json(401, "")
        let ended = await speak(rig)
        #expect(ended.value as? MarinProblem == .sessionEnded)
        #expect(rig.link.phase == .locked)
        #expect(rig.link.issue == .expired)
        let count = rig.mac.requests.count
        let locked = await speak(rig)
        #expect(locked.value.map { MarinProblem($0) } == .notConnected)
        await rig.link.warmVoice()
        #expect(rig.mac.requests.count == count)
    }

    /// The wall clock moves by `shift` seconds: past the twelve hours, or back.
    @Test(arguments: [SignInWindow.cap, -SignInWindow.wallTolerance - 1])
    func aSignInThatIsOverSendsNoAnswerAndAsksForTheUnlock(shift: TimeInterval) async throws {
        let wall = OSAllocatedUnfairLock(initialState: Date(timeIntervalSince1970: 1_000_000))
        let rig = Rig(clock: SignInClock(continuous: { 0 }, wall: { wall.withLock { $0 } }))
        await rig.pair()
        try #require(rig.link.phase == .ready)
        rig.mac[path] = .pieces(Self.ndjson, [sound([0, 64]), done], ends: true)
        rig.mac[preparePath] = .json(204, "")
        let open = await speak(rig)
        #expect(open.value == nil && open.samples == [0.5])
        let count = rig.mac.requests.count
        wall.withLock { $0 += shift }
        await rig.link.warmVoice()
        let over = await speak(rig)
        #expect(over.value.map { MarinProblem($0) } == .sessionEnded)
        #expect(over.samples.isEmpty)
        #expect(rig.mac.requests.count == count)
        #expect(rig.link.phase == .locked)
        #expect(rig.link.issue == .expired)
    }

    enum Closing: CaseIterable { case cancelled, locked, unpaired }

    @Test(arguments: Closing.allCases) func theRequestIsClosedAtOnce(by closing: Closing) async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .pieces(Self.ndjson, [sound([0, 64])], ends: false)
        let heard = Heard()
        let task = Task { try await rig.link.speak("Hello.") { heard.add($0) } }
        try await until { heard.samples == [0.5] }
        #expect(rig.mac.closed(path) == 0)
        switch closing {
        case .cancelled: task.cancel()
        case .locked: rig.link.lock()
        case .unpaired: rig.link.unpair()
        }
        let result = await task.result
        #expect(throws: (any Error).self) { try result.get() }
        try await until { rig.mac.closed(path) == 1 }
    }

    /// The gateway sends about 11 KB in a line.
    @Test(arguments: [(65_536, true), (65_537, false)]) func aLineOverTheLimitIsAnError(size: Int, isRead: Bool) async throws {
        let rig = try await Rig.paired()
        let start = #"{"audio":"AEA=""#
        let long = line(start + String(repeating: " ", count: size - start.utf8.count - 1) + "}")
        rig.mac[path] = .pieces(Self.ndjson, [sound([0, 64]), long, done], ends: true)
        let end = await speak(rig)
        #expect((end.value == nil) == isRead)
        #expect(end.samples == (isRead ? [0.5, 0.5] : [0.5]))
    }

    /// 9000 bytes of text are about ten minutes of speech.
    @Test func anAnswerOverTheLimitIsNotSent() async throws {
        let rig = try await Rig.paired()
        // The gateway refuses a body over 64 KiB. JSON writes this character with six bytes.
        #expect(try MarinClient.body(for: String(repeating: "\u{1}", count: 9_000)).count <= 65_536)
        let long = await speak(rig, String(repeating: "a", count: 9_001))
        #expect(long.value as? MarinProblem == .tooLong)
        #expect(rig.mac.count(path) == 0)
    }
}

/// Marin as `AnswerVoice` sees her.
private final class FakeMarin: Sendable {
    enum Act: Sendable {
        case sound([Float]), fail(MarinProblem)
        /// Until the request is cancelled. The end takes 50 ms, and a last sound comes too late.
        case hang
    }
    private struct State { var acts: [[Act]]; var asked: [String] = []; var open = 0; var mostOpen = 0; var warmed = 0 }
    private let state: OSAllocatedUnfairLock<State>
    /// One list for each request; the last one also serves all later requests.
    init(_ acts: [Act]...) { state = OSAllocatedUnfairLock(initialState: State(acts: acts)) }
    var asked: [String] { state.withLock { $0.asked } }
    var mostOpen: Int { state.withLock { $0.mostOpen } }
    var warmed: Int { state.withLock { $0.warmed } }
    func warm() { state.withLock { $0.warmed += 1 } }

    func speak(_ text: String, _ receive: @escaping MarinClient.Receive) async throws {
        let acts = state.withLock { state in
            state.asked.append(text)
            state.open += 1
            state.mostOpen = max(state.mostOpen, state.open)
            return state.acts.count > 1 ? state.acts.removeFirst() : state.acts.first ?? []
        }
        defer { state.withLock { $0.open -= 1 } }
        for act in acts {
            switch act {
            case .sound(let samples): receive(samples)
            case .fail(let problem): throw problem
            case .hang:
                while !Task.isCancelled { try? await Task.sleep(for: .milliseconds(5)) }
                await Task { try? await Task.sleep(for: .milliseconds(50)) }.value
                receive([9])
                throw CancellationError()
            }
        }
    }
}

/// One sample with the length of the text. "Fail." makes no sound, and "Quiet." finds no voice.
final class FakeApple: SpeechSource {
    let sampleRate = 24_000.0
    private let texts = OSAllocatedUnfairLock(initialState: [String]())
    var spoken: [String] { texts.withLock { $0 } }
    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        texts.withLock { $0.append(text) }
        return AsyncThrowingStream { output in
            switch text {
            case "Fail.": output.finish(throwing: SpeechSourceError.timedOut)
            case "Quiet.": output.finish(throwing: SpeechSourceError.noVoice)
            default:
                output.yield([Float(text.count)])
                output.finish()
            }
        }
    }
}

private final class Notes: Sendable {
    private let all = OSAllocatedUnfairLock(initialState: [MarinProblem]())
    var problems: [MarinProblem] { all.withLock { $0 } }
    func add(_ problem: MarinProblem) { all.withLock { $0.append(problem) } }
}

@Suite(.timeLimit(.minutes(1)))
struct AnswerVoiceTests {
    private let apple = FakeApple(), notes = Notes()

    private func make(_ marin: FakeMarin, patience: Duration = .seconds(6)) -> AnswerVoice {
        let voice = AnswerVoice(apple: apple, marin: { try await marin.speak($0, $1) }, prepare: { marin.warm() },
                                patience: patience, retryPause: .milliseconds(10))
        voice.whenFallingBack { [notes] in notes.add($0) }
        return voice
    }
    private func answer(_ voice: AnswerVoice, _ text: String) async -> Ended<(any Error)?> {
        #expect(voice.takes(text, isAllowed: true))
        return await read(voice.audio(for: text))
    }

    @Test func oneAnswerIsOneRequest() async {
        let marin = FakeMarin([.sound([1]), .sound([2])])
        let end = await answer(make(marin), "One. Two. Three.")
        #expect(end.samples == [1, 2])
        #expect(end.value == nil)
        #expect(marin.asked == ["One. Two. Three."])
        #expect(apple.spoken.isEmpty && notes.problems.isEmpty)
    }

    /// Only the one part that the app named, and only once.
    @Test func everythingElseGoesToTheAppleVoice() async {
        let marin = FakeMarin([.sound([1])]), voice = make(marin)
        #expect(await read(voice.audio(for: "One.")).samples == [4])
        #expect(!voice.takes("Two.", isAllowed: false))
        _ = await read(voice.audio(for: "Two."))
        #expect(marin.asked.isEmpty)
        _ = await answer(voice, "Three.")
        _ = await read(voice.audio(for: "Three."))
        #expect(marin.asked == ["Three."])
        #expect(apple.spoken == ["One.", "Two.", "Three."])
        #expect(notes.problems.isEmpty)
    }

    @Test(arguments: [MarinProblem.refused, .unreachable, .sessionEnded, .notConnected, .busy])
    func eachFailureWithoutSoundGivesTheAppleVoice(problem: MarinProblem) async {
        let marin = FakeMarin([.fail(problem)])
        let end = await answer(make(marin), "One. Seven.")
        #expect(end.samples == [4, 6], "the whole answer, once")
        #expect(end.value == nil)
        #expect(apple.spoken == ["One.", "Seven."])
        #expect(notes.problems == [problem])
        #expect(marin.asked.count == (problem == .busy ? 2 : 1))
    }

    @Test func aBusyMacIsAskedOnceMore() async {
        let marin = FakeMarin([.fail(.busy)], [.sound([1])])
        #expect(await answer(make(marin), "One.").samples == [1])
        #expect(marin.asked.count == 2 && marin.mostOpen == 1)
        #expect(apple.spoken.isEmpty && notes.problems.isEmpty)
    }

    /// Her sound comes after the Apple voice has got the answer.
    @Test func noSoundInTimeGivesTheAppleVoiceAlone() async {
        let marin = FakeMarin([.hang])
        let end = await answer(make(marin, patience: .milliseconds(50)), "One.")
        #expect(end.samples == [4])
        #expect(notes.problems == [.late])
        #expect(marin.asked.count == 1)
    }

    @Test func anEndWithoutAnySoundIsNoSuccess() async {
        #expect(await answer(make(FakeMarin([])), "One.").samples == [4])
        #expect(notes.problems == [.broken])
    }

    @Test func nothingStartsAgainAfterTheFirstSound() async {
        let marin = FakeMarin([.sound([1]), .fail(.refused)])
        let end = await answer(make(marin), "One. Two.")
        #expect(end.samples == [1])
        #expect(end.value is AnswerVoice.PartNotSpoken)
        #expect(marin.asked.count == 1)
        #expect(apple.spoken.isEmpty && notes.problems.isEmpty)
    }

    /// A replaced or stopped answer: the package stops reading. The Mac has two places for all devices.
    @Test func theNextRequestWaitsUntilTheOldOneIsClosed() async throws {
        let marin = FakeMarin([.sound([1]), .hang], [.sound([2])]), voice = make(marin)
        #expect(voice.takes("One.", isAllowed: true))
        let reading = Task { [stream = voice.audio(for: "One.")] in await read(stream) }
        while marin.asked.isEmpty { await Task.yield() }
        reading.cancel()
        _ = await reading.value
        #expect(await answer(voice, "Two.").samples == [2])
        #expect(marin.asked == ["One.", "Two."])
        #expect(marin.mostOpen == 1)
        #expect(apple.spoken.isEmpty && notes.problems.isEmpty)
    }

    @Test func aTooLongAnswerIsNoPartForMarin() {
        let marin = FakeMarin([.sound([1])])
        let voice = make(marin)
        #expect(voice.takes(String(repeating: "a", count: 9_000), isAllowed: true))
        #expect(notes.problems.isEmpty)
        #expect(!voice.takes(String(repeating: "a", count: 9_001), isAllowed: true))
        #expect(notes.problems == [.tooLong])
        #expect(marin.asked.isEmpty)
    }

    @Test func aGapInTheAppleVoiceIsNoSuccessEither() async {
        let voice = make(FakeMarin([.fail(.refused)]))
        let part = await answer(voice, "One. Fail. Seven.")
        #expect(part.samples == [4, 6])
        #expect(part.value is AnswerVoice.PartNotSpoken)
        #expect(await answer(voice, "Fail.").value is AnswerVoice.NotSpoken)
        #expect(await answer(voice, "Quiet. One.").value as? SpeechSourceError == .noVoice)
        #expect(apple.spoken.last == "Quiet.")
    }
}

/// The conversation with Marin. The fake conversation reads no sound, so these tests read it.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct MarinConversationTests {
    private let service = FakeConversation(), replies = FakeReplies(), apple = FakeApple()
    private let suite = "marin-" + UUID().uuidString

    private func listening(_ marin: FakeMarin, isOn: Bool? = true) async throws -> (ConversationModel, AnswerVoice) {
        let defaults = try #require(UserDefaults(suiteName: suite))
        let voice = AnswerVoice(apple: apple, marin: { try await marin.speak($0, $1) }, prepare: { marin.warm() })
        let model = ConversationModel(service: service, replies: replies, voice: voice, defaults: defaults)
        if let isOn { model.marin.isOn = isOn }
        model.start()
        try await until { service.stream.starts == 1 }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.listening)
        try await until { model.activity == .listening }
        return (model, voice)
    }
    private func say(_ words: String) { service.stream.send(.turn(VoiceTurn(text: words))) }
    private func end(_ model: ConversationModel) async {
        await model.stop()
        UserDefaults().removePersistentDomain(forName: suite)
    }

    @Test func nothingIsAskedOfMarinBeforeTheYes() async throws {
        let marin = FakeMarin([.sound([1])])
        let (model, voice) = try await listening(marin, isOn: nil)
        #expect(model.marin.mustAsk)
        for (words, isOn) in [("one", nil), ("two", false), ("three", true), ("four", false)] as [(String, Bool?)] {
            if let isOn { model.marin.isOn = isOn }
            say(words)
            try await until { service.spoken.last == "re: \(words)" && !model.isAnswering }
            _ = await read(voice.audio(for: "re: \(words)"))
            for event in [.speaking, .replyEnded(.init(end: .finished)), .listening] as [ConversationEvent] { service.stream.send(event) }
            try await until { !model.isPreparingVoice && model.activity == .listening }
            for _ in 0..<50 { await Task.yield() }
            #expect(marin.asked == (["three", "four"].contains(words) ? ["re: three"] : []))
        }
        #expect(service.whole == ["re: three"])
        try await until { marin.warmed == 1 }
        #expect(apple.spoken == ["re: one", "re: two", "re: four"])
        await end(model)
    }

    @Test func theQuestionIsAskedOnceAndSaysWhereTheTextGoes() throws {
        let defaults = try #require(UserDefaults(suiteName: suite))
        let setting = MarinSetting(defaults: defaults)
        #expect(setting.mustAsk && !setting.isOn)
        setting.isOn = false
        #expect(!MarinSetting(defaults: defaults).mustAsk, "a no is an answer too")
        setting.isOn = true
        #expect(MarinSetting(defaults: defaults).isOn)
        for part in ["an AI voice from OpenAI", "your Mac sends the text of your assistant's answers to OpenAI", "Your own voice stays on this device"] {
            #expect(MarinSetting.text.contains(part), "\(part)")
        }
        UserDefaults().removePersistentDomain(forName: suite)
    }

    @Test func theAppleVoiceComesWithOneNote() async throws {
        let marin = FakeMarin([.fail(.refused)])
        let (model, voice) = try await listening(marin)
        for words in ["one", "two"] {
            say(words)
            try await until { service.spoken.last == "re: \(words)" }
            let heard = await read(voice.audio(for: "re: \(words)"))
            #expect(!heard.samples.isEmpty)
            service.stream.send(.replyEnded(.init(end: .finished)))
        }
        try await until { !model.notices.isEmpty }
        for _ in 0..<50 { await Task.yield() }
        #expect(model.notices.map(\.text) == ["An Apple voice speaks this answer. Your Mac could not get the Marin voice."])
        await end(model)
    }

    /// The user speaks while the Apple voice finishes the last answer. Listening ends after that turn, not in it.
    @Test func wordsAfterAnEndedSessionBecomeACard() async throws {
        let (model, voice) = try await listening(FakeMarin([.fail(.sessionEnded)]))
        say("one")
        try await until { service.spoken == ["re: one"] && !model.isAnswering }
        _ = await read(voice.audio(for: "re: one"))
        service.stream.send(.speaking)
        try await until { model.activity == .speaking && !model.notices.isEmpty }
        for event in [.replyEnded(.init(end: .interruptedByUser)), .listening, .text("two")] as [ConversationEvent] { service.stream.send(event) }
        try await until { model.liveText == "two" }
        for _ in 0..<50 { await Task.yield() }
        #expect(model.microphone.state == .open)
        say("two")
        let limit = ContinuousClock.now + .seconds(10)
        while model.microphone.state.isRunning, ContinuousClock.now < limit { await Task.yield() }
        #expect(model.microphone.state == .closed)
        #expect(model.drafts.map(\.text) == ["two"])
        #expect(model.drafts.map(\.wasSent) == [false])
        #expect(replies.sent == ["one"])
        #expect(model.notices.count == 1)
        await end(model)
    }

    @Test func aBrokenAnswerGetsALineAndNoCopyOfItsText() async throws {
        let (model, _) = try await listening(FakeMarin([.sound([1])]))
        func fail(_ words: String, _ error: any Error) async throws {
            say(words)
            try await until { service.spoken.last == "re: \(words)" }
            for event in [.speaking, .replyPartFailed(.init(text: "re: \(words)", reason: .failed(.init(error)))),
                          .replyEnded(.init(end: .finished, failedParts: 1)), .listening] as [ConversationEvent] { service.stream.send(event) }
        }
        try await fail("one", AnswerVoice.PartNotSpoken())
        try await until { model.messages.contains(where: \.isPartlySpoken) }
        #expect(model.messages.map(\.isPartlySpoken) == [false, true])
        #expect(model.notices.isEmpty)
        #expect(Message.partNote == "Part was not spoken. Read it above.")
        try await fail("two", AnswerVoice.NotSpoken())
        try await until { model.notices.count == 1 }
        #expect(model.notices.map(\.text) == ["The answer was not spoken: The voice made no sound."])
        #expect(model.messages.map(\.isPartlySpoken) == [false, true, false, false])
        await end(model)
    }

    @Test func newWordsReplaceAnAnswerThatIsBeingPrepared() async throws {
        let (model, _) = try await listening(FakeMarin([.sound([1])]))
        #expect(!model.isPreparingVoice)
        say("one")
        try await until { service.whole == ["re: one"] && !model.isAnswering }
        #expect(model.isPreparingVoice)
        say("yes")
        try await until { model.drafts.count == 1 }
        #expect(service.silenced == 0 && model.isPreparingVoice)
        say("two")
        try await until { service.silenced == 1 }
        service.stream.send(.replyEnded(.init(end: .stopped)))
        try await until { service.whole == ["re: one", "re: two"] }
        #expect(model.messages.map(\.isReplaced) == [false, true, false, false])
        service.stream.send(.speaking)
        try await until { !model.isPreparingVoice }
        await end(model)
    }

    /// The answers go to OpenAI when the user chose the Marin voice.
    @Test func theManifestNamesTheTextOfTheAnswers() throws {
        let url = try #require(Bundle.main.url(forResource: "PrivacyInfo", withExtension: "xcprivacy"))
        let list = try PropertyListSerialization.propertyList(from: Data(contentsOf: url), format: nil)
        let manifest = try #require(list as? [String: Any])
        #expect(manifest["NSPrivacyTracking"] as? Bool == false)
        let types = try #require(manifest["NSPrivacyCollectedDataTypes"] as? [[String: Any]])
        #expect(types.compactMap { $0["NSPrivacyCollectedDataType"] as? String } == ["NSPrivacyCollectedDataTypeOtherUserContent"])
        #expect(types.first?["NSPrivacyCollectedDataTypeTracking"] as? Bool == false)
        #expect(types.first?["NSPrivacyCollectedDataTypePurposes"] as? [String] == ["NSPrivacyCollectedDataTypePurposeAppFunctionality"])
    }

    @Test func theTextsNameOpenAIAndTheOwnVoice() {
        for text in [PairingView.privacyText, LicensesView.privacyText] {
            #expect(text.contains("your Mac also sends the text of the answers to OpenAI") || text.contains("your Mac sends the text of the answers to OpenAI"))
            #expect(text.contains("voice stays on this device"))
        }
        #expect(VoiceLine.marinText.contains("an AI voice") && VoiceLine.marinText.contains("OpenAI"))
    }
}
