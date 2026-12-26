import CryptoKit
import os
import XCTest
@testable import Trusty

@MainActor private final class Flag { var isSet = false }

/// Keeps what it was asked to play. `playAll` stands for the time it takes to hear it.
@MainActor final class MadeUpPlayer: PhoneSpeechPlayer {
    private(set) var heard: [Int16] = []
    private var waiting: [(frames: Int, played: @MainActor @Sendable (ContinuousClock.Instant) -> Void)] = []
    private(set) var playedFrames = 0
    var broken = false
    var unplayed: Int { waiting.count }

    func schedule(_ data: Data, played: @escaping @MainActor @Sendable (ContinuousClock.Instant) -> Void) throws {
        if broken { throw PhonePlaybackError("The made-up player broke.") }
        heard.append(data.withUnsafeBytes { Int16(littleEndian: $0.loadUnaligned(as: Int16.self)) })
        waiting.append((data.count / 2, played))
    }
    func setPaused(_ paused: Bool, apply: Bool) {}
    func stop() { waiting = [] }

    func playNext() {
        guard !waiting.isEmpty else { return }
        let buffer = waiting.removeFirst()
        playedFrames += buffer.frames
        buffer.played(.now)
    }
    func playAll() { for _ in 0..<waiting.count { playNext() } }
    /// The sentences heard, in order, each named once.
    var order: [Int16] { heard.reduce(into: []) { if $0.last != $1 { $0.append($1) } } }
}

/// A speech source under the test's control. Each sentence's audio carries its own sample value.
@MainActor final class MadeUpSource {
    enum Answer { case audio(frames: Int), held(frames: Int), fails, lost(URLError.Code), breaksOff }
    private let answers: [String: [Answer]]
    private(set) var requests: [String] = []
    private var held: CheckedContinuation<Void, Never>?
    var isHolding: Bool { held != nil }

    init(_ answers: [String: [Answer]]) { self.answers = answers }

    /// Ends the made-up wait. The source ignores cancellation, as a late network answer can.
    func release() {
        held?.resume()
        held = nil
    }

    func speak(_ text: String, receive: @MainActor @Sendable (Data) async throws -> Void) async throws {
        let script = answers[text] ?? [.audio(frames: 100)]
        let attempt = requests.filter { $0 == text }.count
        requests.append(text)
        let value = Int16(text.first?.wholeNumberValue ?? 0) * 1000
        switch script[min(attempt, script.count - 1)] {
        case .audio(let frames): try await send(value, frames, receive)
        case .held(let frames):
            await withCheckedContinuation { held = $0 }
            try await send(value, frames, receive)
        case .fails: throw ChatError("Made-up failure.")
        case .lost(let code): throw URLError(code)
        case .breaksOff:
            try await send(value, 100, receive)
            throw URLError(.networkConnectionLost)
        }
    }

    private func send(_ value: Int16, _ frames: Int, _ receive: @MainActor @Sendable (Data) async throws -> Void) async throws {
        var left = frames
        while left > 0 {
            let count = min(left, 4096)
            try await receive([Int16](repeating: value.littleEndian, count: count).withUnsafeBytes { Data($0) })
            left -= count
        }
    }
}

/// What the speech tests share: a made-up source and player, and waits that end. It holds no test itself.
@MainActor class PhoneSpeechTestCase: XCTestCase {
    static let text = "1 is first. 2 is second. 3 is third."
    static let sentences = ["1 is first.", "2 is second.", "3 is third."]
    let key = ThreadKey(assistant: "sample", thread: "thread")

    /// XCTest makes the members of a test case visible to Objective-C, and this closure cannot be passed there.
    @nonobjc func until(_ what: String, line: UInt = #line, _ condition: () -> Bool) async {
        let deadline = ContinuousClock.now + .seconds(5)
        while !condition(), ContinuousClock.now < deadline { await Task.yield() }
        let met = condition()
        XCTAssertTrue(met, what, line: line)
    }

    func settle() async { for _ in 0..<200 { await Task.yield() } }

    /// The run's outcome. A run that does not end by itself fails the test and is cancelled.
    func outcome(_ run: Task<Void, Error>, _ source: MadeUpSource, line: UInt = #line) async -> Result<Void, Error> {
        let ended = Flag()
        Task { _ = await run.result; ended.isSet = true }
        await until("the reply ends by itself", line: line) { ended.isSet }
        if !ended.isSet {
            run.cancel()
            source.release()
        }
        return await run.result
    }

    func makeAPI(_ gateway: URLProtocol.Type = NoGateway.self) -> ChatAPI {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [gateway]
        #if targetEnvironment(simulator)
        let signer = PhoneSigningKey.simulator(P256.Signing.PrivateKey())
        #else
        let signer = PhoneSigningKey.enclave(try! SecureEnclave.P256.Signing.PrivateKey())
        #endif
        return ChatAPI(session: NativeSession(key: signer, base: URL(string: "https://offline.invalid/api")!,
                                              challenge: "made-up", configuration: config))
    }

    func makeOutput(_ source: MadeUpSource, _ player: MadeUpPlayer,
                            pause: @escaping @MainActor () async throws -> Void = {}) -> PhoneSpeechOutput {
        PhoneSpeechOutput(player: player, source: { try await source.speak($0, receive: $1) }, retryPause: pause)
    }

    func makeChat(_ source: MadeUpSource, _ player: MadeUpPlayer,
                          gateway: URLProtocol.Type = NoGateway.self,
                          pause: @escaping @MainActor () async throws -> Void = {}) -> (PhoneVoiceChat, ChatStore) {
        let store = ChatStore(api: makeAPI(gateway))
        store.selection = key
        store.messages[key] = [Message(id: "t1", fromUser: false, text: Self.text, replyTurnID: "t1")]
        let chat = PhoneVoiceChat(output: makeOutput(source, player, pause: pause))
        chat.attach(store: store, key: key)
        chat.voice.simulateRecognition([], mode: .awake)
        return (chat, store)
    }

    /// Speaks `passages`; `failed` runs for each message about a failed sentence.
    func speak(_ passages: [String], _ output: PhoneSpeechOutput,
                       prepare: @escaping @MainActor () -> Void = {},
                       failed: @escaping @MainActor () -> Void = {}) -> Task<Void, Error> {
        let api = makeAPI()
        return Task {
            var left = passages
            try await output.speak(next: { left.isEmpty ? nil : left.removeFirst() }, api: api,
                                   prepareNext: prepare, onPartUnspoken: failed, beforePlay: {}, onSpeechPlayed: { _ in })
        }
    }
}
