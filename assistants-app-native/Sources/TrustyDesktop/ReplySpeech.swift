import AVFAudio
import Foundation
import Observation

extension ChatAPI {
    func prepareVoice() async {
        var request = URLRequest(url: session.base.appending(path: "speech/prepare"), timeoutInterval: 5)
        request.httpMethod = "POST"
        request.httpBody = Data("{}".utf8)
        // Optional latency optimization. A normal speech request also works cold.
        guard let signed = try? session.signed(request) else { return }
        _ = try? await session.transport.data(for: signed)
    }


}

@MainActor
protocol ReplyAudioOutput {
    func enqueue(_ data: Data, played: @escaping @MainActor @Sendable () -> Void) throws
    func setPaused(_ paused: Bool)
    func stop()
}

extension ReplyAudioOutput { func setPaused(_ paused: Bool) {} }

/// In an awake conversation, render and capture share the voice-processing echo reference.
@MainActor @Observable
final class DialogueAudioGraph {
    private var engine: AVAudioEngine?
    private(set) var player = AVAudioPlayerNode()
    let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
    let echo = PlaybackEchoReference()
    var usesPlainMicrophone = false
    private var capturing = false
    private var playing = false

    func acquire(capture: Bool) throws -> AVAudioEngine {
        guard (capture ? !playing : !capturing) else {
            throw ChatError("The other side of the voice conversation is still using audio.")
        }
        let current = engine ?? AVAudioEngine()
        if engine == nil {
            if capture {
                try current.inputNode.setVoiceProcessingEnabled(true)
                guard current.inputNode.isVoiceProcessingEnabled else {
                    throw ChatError("Echo cancellation is unavailable for this audio device.")
                }
                current.inputNode.isVoiceProcessingInputMuted = !capture
            }
            player = AVAudioPlayerNode()
            // Keep the output unit at the device rate; the mixer converts Marin's 24 kHz PCM.
            let device = current.outputNode.inputFormat(forBus: 0)
            if device.sampleRate > 0 && device.channelCount > 0 {
                current.connect(current.mainMixerNode, to: current.outputNode, format: device)
            }
            current.attach(player)
            current.connect(player, to: current.mainMixerNode, format: format)
            let echo = self.echo
            player.installTap(onBus: 0, bufferSize: 480, format: format) { @Sendable buffer, time in
                echo.rendered(buffer, at: time)
            }
            engine = current
        }
        if capture {
            current.inputNode.isVoiceProcessingInputMuted = false
            capturing = true
        } else { playing = true }
        return current
    }

    func release(capture: Bool) {
        if capture {
            capturing = false
            if playing { engine?.inputNode.isVoiceProcessingInputMuted = true }
        } else { playing = false }
        if !capturing && !playing {
            player.removeTap(onBus: 0)
            engine?.stop()
            engine = nil
        }
    }
}

@MainActor
private final class MarinAudioOutput: ReplyAudioOutput {
    private let graph: DialogueAudioGraph
    private let engine: AVAudioEngine
    private let player: AVAudioPlayerNode
    private let format: AVAudioFormat

    init(graph: DialogueAudioGraph) throws {
        self.graph = graph
        engine = try graph.acquire(capture: false)
        player = graph.player
        format = graph.format
    }

    private var paused = false

    func setPaused(_ paused: Bool) {
        self.paused = paused
        if paused { player.pause() } else if engine.isRunning { player.play() }
    }

    func enqueue(_ data: Data, played: @escaping @MainActor @Sendable () -> Void) throws {
        let frames = AVAudioFrameCount(data.count / 2)
        guard frames > 0, data.count.isMultiple(of: 2),
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames),
              let samples = buffer.floatChannelData?[0] else { throw ChatError("Received invalid voice audio.") }
        buffer.frameLength = frames
        data.withUnsafeBytes { raw in
            for i in 0..<Int(frames) {
                let sample = raw.loadUnaligned(fromByteOffset: i * 2, as: Int16.self)
                samples[i] = Float(Int16(littleEndian: sample)) / 32768
            }
        }
        if !engine.isRunning { try engine.start() }
        player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { @Sendable _ in
            Task { @MainActor in played() }
        }
        if !paused && !player.isPlaying { player.play() }
    }

    func stop() {
        player.stop()
        graph.release(capture: false)
    }
}

@MainActor @Observable
final class ReplySpeech {
    typealias Stream = @Sendable (String, @MainActor @Sendable (Data) throws -> Void) async throws -> Void
    private(set) var activeID: String?
    private(set) var errorID: String?
    private(set) var error: String?
    @ObservationIgnored private var task: Task<Void, Never>?
    private(set) var generation = UUID()
    @ObservationIgnored private var pending = 0
    @ObservationIgnored private var complete = false
    @ObservationIgnored private let makeOutput: () throws -> any ReplyAudioOutput
    @ObservationIgnored private var output: (any ReplyAudioOutput)?
    @ObservationIgnored private let cache = NSCache<NSString, NSData>()
    @ObservationIgnored weak var dialogueMicrophone: DesktopDictation?
    var resumeListeningAfter: ContinuousClock.Instant? {
        lastPlayback.map { $0.end + .milliseconds(650) }
    }

    let audioGraph: DialogueAudioGraph
    init(makeOutput: (() throws -> any ReplyAudioOutput)? = nil) {
        let graph = DialogueAudioGraph()
        audioGraph = graph
        self.makeOutput = makeOutput ?? { try MarinAudioOutput(graph: graph) }
        cache.totalCostLimit = 16 * 1024 * 1024
    }

    @ObservationIgnored private var progressiveID: String?
    @ObservationIgnored private var consumed = 0
    @ObservationIgnored private var passages: AsyncStream<String>.Continuation?
    private(set) var paused = false
    private var spokenText = ""
    @ObservationIgnored private var renderStart: ContinuousClock.Instant?
    @ObservationIgnored private var lastPlayback: (text: String, start: ContinuousClock.Instant, end: ContinuousClock.Instant)?

    func echoReference(at now: ContinuousClock.Instant = .now) -> String {
        if activeID != nil { return spokenText }
        if let lastPlayback, now < lastPlayback.end + .seconds(2) { return lastPlayback.text }
        return ""
    }

    func echoReference(forHypothesisEnding end: ContinuousClock.Instant?) -> String {
        if let end, let lastPlayback, end >= lastPlayback.start - .milliseconds(200),
           end <= lastPlayback.end + .milliseconds(350),
           renderStart.map({ end < $0 }) ?? true { return lastPlayback.text }
        return echoReference()
    }

    func setPaused(_ value: Bool) {
        guard value != paused else { return }
        paused = value
        output?.setPaused(value)
    }

    /// A part holds whole sentences up to this many characters, about 40 s of speech. A failure costs one part, and
    /// each part is a request with a price: a reply of n characters makes at most 1 + 2n/600 of them.
    private static let partLimit = 600

    /// The end of each sentence. A search with `.backwards` finds the first match for a regular expression, not the last.
    private static func sentenceEnds(in text: Substring) -> [String.Index] {
        var ends: [String.Index] = [], from = text.startIndex
        while let end = text.range(of: #"[.!?。！？](?<!\bDr\.)(?=\s)|\n"#, options: .regularExpression, range: from..<text.endIndex) {
            ends.append(end.upperBound)
            from = end.upperBound
        }
        return ends
    }

    /// Cuts `text` between sentences only; a longer sentence is a part of its own, which the server cuts itself.
    private static func parts(_ text: String) -> [String] {
        var parts = [""], from = text.startIndex
        for end in sentenceEnds(in: text[...]) + [text.endIndex] {
            let sentence = text[from..<end]
            if parts[parts.count - 1].count + sentence.count > partLimit { parts.append("") }
            parts[parts.count - 1] += sentence
            from = end
        }
        // #14217: the server refuses text without a word, such as "---".
        return parts.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { $0.contains { $0.isLetter || $0.isNumber } }
    }

    /// The store supplies cumulative text. Only send each stable sentence once.
    func progress(_ id: String, text: String, final: Bool, stream: @escaping Stream) {
        let offset = progressiveID == id ? consumed : 0
        let remaining = text.dropFirst(offset)
        var boundary = Self.sentenceEnds(in: remaining).last
        // A long opening sentence can start playing at its first substantial clause.
        // Keep subsequent passages sentence-sized to avoid extra synthesis requests.
        if !final, offset == 0, boundary == nil,
           let clause = remaining.range(of: #"[,;:](?=\s)|[—–]"#, options: [.regularExpression, .backwards]),
           remaining[..<clause.upperBound].count >= 48 {
            boundary = clause.upperBound
        }
        guard let end = final ? remaining.endIndex : boundary else { return }
        let passage = String(remaining[..<end])
        if progressiveID != id {
            guard !passage.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
            let (queue, writer) = AsyncStream<String>.makeStream()
            let hold = paused
            start(id, text: text, parts: queue, cacheAudio: false, stream: stream)
            setPaused(hold)
            progressiveID = id
            passages = writer
        }
        guard let passages else { return } // Stopped or superseded.
        consumed = offset + passage.count
        let plain = String(DesktopReply.formatted(passage).characters).trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = Self.parts(plain)
        if !parts.isEmpty { spokenText = String(DesktopReply.formatted(String(text.prefix(consumed))).characters) }
        for part in parts { passages.yield(part) }
        if final { passages.finish() }
    }

    func abandonProgress(_ id: String) {
        if activeID == id { stop() }
        progressiveID = id
        passages = nil
    }

    func toggle(_ id: String, text: String, stream: @escaping Stream) {
        let parts = Self.parts(text)
        start(id, text: text, parts: AsyncStream { queue in
            for part in parts { queue.yield(part) }
            queue.finish()
        }, cacheAudio: true, stream: stream)
    }

    /// Speaks `parts` in order, one request each. A part that fails leaves the queued audio alone and the next
    /// part follows, without a second try (#14217).
    private func start(_ id: String, text: String, parts: AsyncStream<String>, cacheAudio: Bool, stream: @escaping Stream) {
        let same = activeID == id
        stop()
        error = nil
        errorID = nil
        guard !same, !text.isEmpty else { return }
        generation = UUID()
        let token = generation
        // Invalidate the input tap and any outstanding recognition callbacks before rendering.
        dialogueMicrophone?.cancel()
        activeID = id
        spokenText = text
        task = Task {
            var begun = false
            do {
                try Task.checkCancellation()
                if cacheAudio, let cached = cache.object(forKey: text as NSString) {
                    let audio = cached as Data
                    for start in stride(from: 0, to: audio.count, by: 24_000) {
                        let end = min(start + 24_000, audio.count)
                        try enqueue(audio.subdata(in: start..<end), token: token)
                        await Task.yield()
                    }
                    guard generation == token else { return }
                } else {
                    var collected = Data()
                    var cacheable = cacheAudio
                    var failure: (any Error)?
                    var failedInRow = 0
                    for await part in parts {
                        try Task.checkCancellation()
                        var received = false
                        do {
                            try await stream(part) { data in
                                try self.enqueue(data, token: token)
                                received = true
                                if cacheable && collected.count + data.count <= 6 * 1024 * 1024 {
                                    collected.append(data)
                                } else {
                                    cacheable = false
                                    collected.removeAll()
                                }
                            }
                            guard received else { throw ChatError("Marin returned no audio.") }
                        } catch {
                            guard generation == token else { return }
                            if error is PlayerFailure { throw error }
                            if failure == nil { report(UnspokenReply.part, id) }
                            failure = error
                        }
                        guard generation == token else { return }
                        begun = begun || received
                        // A server that does not answer is not asked again: each wait is 65 s long.
                        let timedOut = !received && (failure as? URLError)?.code == .timedOut
                        failedInRow = received ? 0 : timedOut ? UnspokenReply.failureLimit : failedInRow + 1
                        if failedInRow == UnspokenReply.failureLimit { break }
                    }
                    guard token == generation else { return }
                    if let failure {
                        cacheable = false
                        if failedInRow == UnspokenReply.failureLimit || !begun {
                            report(UnspokenReply.rest(begun: begun, failure), id)
                        }
                    }
                    if cacheable, !collected.isEmpty { cache.setObject(collected as NSData, forKey: text as NSString, cost: collected.count) }
                }
                complete = true
                finishIfDrained()
            } catch {
                guard generation == token else { return }
                stop()
                report(UnspokenReply.rest(begun: begun, (error as? PlayerFailure)?.cause ?? error), id)
            }
        }
    }

    /// The line under the reply. There is one per reply.
    private func report(_ problem: String, _ id: String) {
        errorID = id
        error = problem
    }

    /// The Mac can no longer play. This ends the reply; a part that fails does not.
    private struct PlayerFailure: Error { let cause: any Error }

    private func enqueue(_ data: Data, token: UUID) throws {
        try Task.checkCancellation()
        guard token == generation else { throw CancellationError() }
        if output == nil {
            do { output = try makeOutput() } catch { throw PlayerFailure(cause: error) }
            output?.setPaused(paused)
            renderStart = .now
        }
        pending += 1
        do {
            try output?.enqueue(data) { [weak self] in
                guard let self, self.generation == token else { return }
                self.pending -= 1
                self.finishIfDrained()
            }
        } catch {
            pending -= 1
            throw error is ChatError ? error : PlayerFailure(cause: error) // A `ChatError`: this audio is unusable.
        }
    }

    private func finishIfDrained() {
        guard complete, pending == 0 else { return }
        stop()
    }

    func stop() {
        if activeID != nil { generation = UUID() }
        passages?.finish()
        passages = nil
        paused = false
        if let renderStart { lastPlayback = (spokenText, renderStart, .now) }
        renderStart = nil
        spokenText = ""
        task?.cancel()
        task = nil
        output?.stop()
        output = nil
        activeID = nil
        pending = 0
        complete = false
    }
}
