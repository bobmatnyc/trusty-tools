import Foundation

/// Why: #14217: a spoken reply must reach its last sentence although the server can need 10 s or more for one.
/// What: requests a reply's sentences in order and hands their signed 24 kHz PCM to a player. It reads ahead,
/// so the next sentence is requested while earlier audio still plays. A sentence that fails is not tried again, as
/// the server did that already: the first one is reported and the next sentence is spoken.
/// Test: `PhoneSpeechOutputTests`, `PlaybackOnsetTests`.
@MainActor
final class PhoneSpeechOutput {
    typealias Source = @MainActor (String, @MainActor @Sendable (Data) async throws -> Void) async throws -> Void

    /// Unplayed audio kept on the phone: 60 s of PCM, about 6 MB in the player.
    static let readAheadFrames = 60 * 24_000

    private let player: any PhoneSpeechPlayer
    private let testSource: Source?
    private var generation: UUID?
    private var task: Task<Void, Error>?
    private var played: AsyncStream<Void>.Continuation?
    private var scheduledFrames = 0
    private var playbackStarted = false
    private var foundSpeech = false
    private var sentenceHasAudio = false

    /// `source` replaces the gateway in tests.
    init(player: any PhoneSpeechPlayer, source: Source? = nil) {
        self.player = player
        testSource = source
    }

    /// Plays each passage `next` hands out, in order, in one playback generation (#13694).
    /// `prepareNext` runs when a sentence is requested and again at its first audio.
    /// `onPartUnspoken` runs once, at the first sentence that was not spoken in full; then it also throws,
    /// after the last audio has played.
    func speak(next: @escaping @MainActor () async -> String?, api: ChatAPI,
               onRequest: @escaping @MainActor () -> Void = {},
               prepareNext: @escaping @MainActor () -> Void = {},
               onPartUnspoken: @escaping @MainActor () -> Void = {},
               beforePlay: @escaping @MainActor () -> Void,
               onSpeechPlayed: @escaping @MainActor (ContinuousClock.Instant) -> Void) async throws {
        stop()
        try Task.checkCancellation()
        let id = UUID()
        generation = id
        let (events, writer) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
        played = writer
        playbackStarted = false
        foundSpeech = false
        let source: Source
        if let testSource { source = testSource } else {
            source = { text, receive in try await api.speak(text, receive: receive) }
        }
        let stream = Task {
            var failure: (any Error)?
            var failedInRow = 0
            while failedInRow < UnspokenReply.failureLimit, let text = await next() {
                try check(id)
                // #14217: the server answers 503 for text without a word, such as "---".
                guard text.contains(where: { $0.isLetter || $0.isNumber }) else { continue }
                onRequest()
                prepareNext()
                let problem = try await request(text, id: id, source: source) { [self] data in
                    if scheduledFrames >= Self.readAheadFrames {
                        for await _ in events where scheduledFrames < Self.readAheadFrames { break }
                    }
                    try check(id)
                    if !playbackStarted { beforePlay(); playbackStarted = true }
                    if !sentenceHasAudio { prepareNext() }
                    try enqueue(data, id: id, onSpeechPlayed: onSpeechPlayed)
                    sentenceHasAudio = true
                }
                if let problem {
                    // #14217: one failed sentence no longer drops the rest of the reply.
                    if failure == nil { onPartUnspoken() }
                    failure = problem
                }
                failedInRow = sentenceHasAudio ? 0 : failedInRow + 1
            }
            if scheduledFrames > 0 {
                for await _ in events where scheduledFrames == 0 { break }
            }
            try check(id)
            if let failure {
                let gaveUp = failedInRow == UnspokenReply.failureLimit || !playbackStarted
                throw ChatError(gaveUp ? UnspokenReply.rest(begun: playbackStarted, failure) : UnspokenReply.part)
            }
        }
        task = stream
        defer { if generation == id { stop() } }
        try await withTaskCancellationHandler {
            try await stream.value
        } onCancel: {
            stream.cancel()
            Task { @MainActor [weak self] in
                if self?.generation == id { self?.stop() }
            }
        }
    }

    private func check(_ id: UUID) throws {
        try Task.checkCancellation()
        guard generation == id else { throw CancellationError() }
    }

    /// One sentence. Returns the problem when it was not spoken in full; throws when playback itself ended.
    private func request(_ text: String, id: UUID, source: Source,
                         receive: @escaping @MainActor @Sendable (Data) async throws -> Void) async throws -> (any Error)? {
        sentenceHasAudio = false
        do {
            try await source(text, receive)
            try check(id)
            return sentenceHasAudio ? nil : ChatError("Marin returned no audio.")
        } catch {
            try check(id)
            if error is PhonePlaybackError { throw error }
            return error
        }
    }

    // Reject silence and very low-level leading noise before marking audio played.
    static func hasSignal(_ data: Data) -> Bool { signalPrefixBytes(data) != nil }

    static func signalPrefixBytes(_ data: Data) -> Int? {
        data.withUnsafeBytes { bytes in
            var above = 0
            for i in 0..<(bytes.count / 2) {
                let sample = Int16(littleEndian: bytes.loadUnaligned(fromByteOffset: 2 * i, as: Int16.self))
                if abs(Int(sample)) > 200 { above += 1 }
                if above >= 12 { return (i + 1) * 2 }
            }
            return nil
        }
    }

    private func enqueue(_ data: Data, id: UUID, onSpeechPlayed: @escaping @MainActor (ContinuousClock.Instant) -> Void) throws {
        guard !data.isEmpty, data.count <= 8192, data.count.isMultiple(of: 2) else {
            throw ChatError("Marin sent an invalid audio frame.")
        }
        guard !foundSpeech, let end = Self.signalPrefixBytes(data) else {
            return try schedule(data, id: id, playedSpeech: nil)
        }
        foundSpeech = true
        try schedule(Data(data.prefix(end)), id: id, playedSpeech: onSpeechPlayed)
        if end < data.count { try schedule(Data(data.dropFirst(end)), id: id, playedSpeech: nil) }
    }

    private func schedule(_ data: Data, id: UUID, playedSpeech: (@MainActor (ContinuousClock.Instant) -> Void)?) throws {
        let count = data.count / 2
        scheduledFrames += count
        try player.schedule(data) { [weak self] playedAt in
            guard let self, generation == id else { return }
            playedSpeech?(playedAt)
            scheduledFrames -= count
            played?.yield(())
        }
    }

    func setPaused(_ value: Bool) {
        player.setPaused(value, apply: generation != nil && (value || scheduledFrames > 0))
    }

    func stop() {
        guard generation != nil else { return }
        generation = nil
        task?.cancel()
        task = nil
        played?.finish()
        played = nil
        player.stop()
        scheduledFrames = 0
    }
}
