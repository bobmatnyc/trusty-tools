import SwiftUI
import AVFAudio

@MainActor @Observable
final class PhoneVoiceChat {
    let voice: PhoneVoice
    private let output: PhoneSpeechOutput
    private var reading: Task<Void, Never>?
    private var generation = UUID()
    private(set) var speaking = false

    // #13694: sentences queue here as the reply streams; playback starts at the first one.
    @ObservationIgnored let reply = PhoneSpokenReply() // internal for PhoneSpokenReplyTests
    @ObservationIgnored private var target: (store: ChatStore, key: ThreadKey)?
    /// True from a reply's first audio to its end, also in a gap between sentences (#14217).
    @ObservationIgnored private(set) var playbackLive = false

    /// `output` and `voice` are made up in tests (#14217, #14218).
    init(output injected: PhoneSpeechOutput? = nil, voice made: PhoneVoice? = nil) {
        let capture = made ?? PhoneVoice()
        voice = capture
        output = injected ?? PhoneSpeechOutput(player: PhoneEnginePlayer(engine: capture.engine, player: capture.player))
        reply.onStart = { [weak self] turn in self?.beginReading(turn) }
    }

    var dialogue: Bool {
        switch voice.mode {
        case .awake, .standby, .muted: true
        default: false
        }
    }

    /// True from the start of the capture to its end, also while a reply is awaited or spoken (#14212). A muted
    /// conversation has closed the microphone.
    var microphoneOn: Bool {
        switch voice.mode {
        case .dictation, .standby, .awake: voice.capturing || !voice.requesting // #14218: also before the first sound.
        case .off, .muted: false
        }
    }

    /// Ends a dictation or a voice conversation at once. The words heard so far go to the draft and are not sent.
    func stopListening() {
        stopReading()
        voice.stop()
    }

    /// Turns of a conversation that the Mac has not accepted yet. One that it refuses goes to the draft.
    @ObservationIgnored private var undelivered: Set<UUID> = []

    /// Before a jump out of the app (#14218): ends a live dictation or conversation and waits for its last words. They go
    /// to the draft and are not sent. False when, after a bounded wait, a turn may still come back to the draft.
    /// Test: `PhoneShortcutDraftTests`.
    func endListening() async -> Bool {
        if voice.mode != .off, voice.mode != .muted {
            await voice.endListening()
            stopReading()
        }
        let limit = ContinuousClock.now + .milliseconds(1500)
        while !undelivered.isEmpty, ContinuousClock.now < limit {
            do { try await Task.sleep(for: .milliseconds(20)) } catch { break }
        }
        return undelivered.isEmpty
    }

    private(set) var heldTurn: String?
    private var speechEnd: ContinuousClock.Instant?
    private var utteranceSubmitted: ContinuousClock.Instant?
    private var turnAccepted: ContinuousClock.Instant?

    /// The Send button. Dictation still running ends first, so its last words go with the message.
    func send(store: ChatStore, key: ThreadKey) async {
        if voice.mode == .dictation { await voice.endDictation() }
        let submitted = ContinuousClock.now
        await store.send(key) { [weak self] turn in
            self?.accepted(turn, store: store, key: key, end: nil, submitted: submitted)
        }
        releaseHold(store: store, key: key)
    }

    private func accepted(_ turn: String, store: ChatStore, key: ThreadKey,
                          end: ContinuousClock.Instant?, submitted: ContinuousClock.Instant) {
        if let end { VoiceTiming.mark("speech_end", turn: turn, at: end) } // #13694
        guard voice.mode == .awake, store.selection == key else { return }
        heldTurn = turn
        speechEnd = end
        utteranceSubmitted = submitted
        turnAccepted = .now
    }

    private func releaseHold(store: ChatStore, key: ThreadKey) {
        if store.errors[key] != nil || (heldTurn != nil && store.completedSpeechTurn[key] != heldTurn) {
            heldTurn = nil
        }
    }

    func attach(store: ChatStore, key: ThreadKey) {
        let box = store.draftBox
        voice.onKeep = { box.append($0, to: key) }
        store.endListening = { [weak self] in await self?.endListening() ?? true }
        // #13703: Stop before a turn's first audio silences that turn, whatever happens to the request.
        store.replyStopAsked = { [weak self] turn in
            guard let self else { return }
            if reply.turn != turn { reply.silence(turn) }
            else if !playbackLive { stopReading() }
            else { return }
            if heldTurn == turn { heldTurn = nil } // Show its text.
        }
        voice.onSpeechEnding = { [weak store] in
            guard let store, store.selection == key else { return }
            Task { await store.api.prepareSpeech() }
        }
        voice.onPlaybackPause = { [weak self] paused in self?.output.setPaused(paused) }
        voice.onPlaybackStop = { [weak self] in self?.stopReading() }
        voice.onUtterance = { [weak self, weak store] words in
            guard let self, let store else { box.append(words, to: key); return }
            stopReading()
            voice.setWaiting(true)
            let end = voice.lastUtteranceEnd, id = UUID()
            undelivered.insert(id)
            Task { @MainActor in
                let submitted = ContinuousClock.now
                await VoiceDelivery.deliver(words, to: key, in: store,
                                            interactive: { self.voice.mode == .awake && store.selection == key }) { turn in
                    self.undelivered.remove(id)
                    self.accepted(turn, store: store, key: key, end: end, submitted: submitted)
                }
                self.undelivered.remove(id)
                self.releaseHold(store: store, key: key)
                if store.selection == key, !self.speaking, self.heldTurn == nil { self.voice.setWaiting(false) }
            }
        }
    }

    /// Streamed reply text (#13694). Speaks only the turn the server marked with `reply_received`,
    /// only while it streams, and never a device-Bedrock turn, which keeps its read-at-completion path.
    func progress(store: ChatStore, key: ThreadKey) {
        guard voice.mode == .awake, store.selection == key, !store.stopping.contains(key),
              let turn = store.streamingReplyText[key], store.lastDeviceInferenceTurn[key] != turn,
              let message = store.messages[key]?.last, message.id == turn,
              store.isStreaming(message, in: key) else { return }
        target = (store, key)
        // #14217: a reply that breaks off closes its queue, so speech ends after the text received.
        store.replyCutShort = { [weak self] turn, text in
            guard let self, self.reply.turn == turn else { return }
            // #14217: a reply that ends with voice mode off starts no speech.
            if !self.playbackLive, self.voice.mode != .awake {
                self.stopReading()
                return
            }
            self.reply.finish(turn: turn, text: ReplyPart.spoken(text, final: true))
            self.syncEcho()
        }
        reply.progress(turn: turn, text: ReplyPart.spoken(message.text, final: false))
        syncEcho()
    }

    /// The completed reply: queues what streaming did not, once per turn.
    func read(_ turn: String?, store: ChatStore, key: ThreadKey) {
        guard voice.mode == .awake, let turn, store.selection == key,
              let message = store.messages[key]?.last(where: { $0.replyTurnID == turn }),
              !message.text.isEmpty else { return }
        target = (store, key)
        reply.finish(turn: turn, text: ReplyPart.spoken(message.text, final: true))
        syncEcho()
    }

    /// Echo filtering compares heard words with everything queued for playback so far.
    private func syncEcho() {
        if playbackLive { voice.setPlayback(active: true, text: reply.queuedText) }
    }

    private func beginReading(_ turn: String) {
        guard let (store, key) = target else { return }
        if speaking { stopPlayback() }
        let id = UUID()
        generation = id
        speaking = true
        voice.setWaiting(true)
        reading = Task {
            do {
                var speechRequested: ContinuousClock.Instant?
                var firstPCM: ContinuousClock.Instant?
                try await output.speak(next: { [weak self] in await self?.reply.next(turn) ?? nil }, api: store.api, onRequest: {
                    if speechRequested == nil {
                        speechRequested = .now
                        VoiceTiming.mark("tts_request", turn: turn) // #13694
                    }
                }, prepareNext: {
                    // #14217: a warm speech worker serves one request, so warm the next sentence's too.
                    if self.reply.hasMore(turn) { Task { await store.api.prepareSpeech() } }
                }, onPartUnspoken: {
                    guard self.generation == id else { return }
                    self.heldTurn = nil // #14217: show the text that was not spoken.
                    store.errors[key] = UnspokenReply.part
                }) {
                    firstPCM = .now
                    VoiceTiming.mark("first_pcm", turn: turn)
                    self.playbackLive = true
                    self.voice.setPlayback(active: true, text: self.reply.queuedText)
                    self.voice.setWaiting(false)
                } onSpeechPlayed: { playedAt in
                    guard self.generation == id else { return }
                    VoiceTiming.mark("first_audible", turn: turn, at: playedAt) // #13694
                    self.heldTurn = nil
                    if let end = self.speechEnd {
                        func milliseconds(_ time: ContinuousClock.Instant) -> Int64 {
                            let elapsed = end.duration(to: time).components
                            return elapsed.seconds * 1000 + elapsed.attoseconds / 1_000_000_000_000_000
                        }
                        let ms = milliseconds(playedAt)
                        let session = AVAudioSession.sharedInstance()
                        let measurement = PhoneVoiceMeasurement(
                            turn: turn, recorded: .now,
                            build: Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "",
                            inferenceRoute: store.lastDeviceInferenceTurn[key] == turn ? "device-bedrock" : "mac-runner",
                            submittedMS: self.utteranceSubmitted.map(milliseconds),
                            acceptedMS: self.turnAccepted.map(milliseconds),
                            speechRequestedMS: milliseconds(speechRequested ?? playedAt),
                            firstPCMMS: firstPCM.map(milliseconds), milliseconds: ms, volume: session.outputVolume,
                            outputs: session.currentRoute.outputs.map { $0.portType.rawValue }
                        )
                        if let data = try? JSONEncoder().encode(measurement) {
                            try? data.write(to: URL.cachesDirectory.appending(path: "voice-turn-timing.json"), options: .atomic)
                        }
                        try? Data(String(ms).utf8).write(to: URL.cachesDirectory.appending(path: "voice-end-to-played-ms"), options: .atomic)
                    }
                }
            } catch {
                let problem = error is PhonePlaybackError ? UnspokenReply.rest(begun: playbackLive, error) : error.localizedDescription
                // The message about a part shows since that part failed, unless a reload cleared it.
                if !Task.isCancelled, generation == id, store.selection == key,
                   problem != UnspokenReply.part || store.errors[key] == nil {
                    store.errors[key] = problem
                }
            }
            guard generation == id else { return }
            heldTurn = nil
            speaking = false
            playbackLive = false
            reading = nil
            voice.setPlayback(active: false, text: "")
            voice.setWaiting(false)
        }
    }

    func stopReading() {
        heldTurn = nil
        speechEnd = nil
        // #13694: the interrupted turn speaks no further sentence, even before its first one is queued.
        reply.cancel()
        stopPlayback()
    }

    private func stopPlayback() {
        guard speaking || reading != nil else { return }
        generation = UUID()
        reading?.cancel()
        reading = nil
        output.stop()
        speaking = false
        playbackLive = false
        voice.setPlayback(active: false, text: "")
        voice.setWaiting(false)
    }

    func disconnect() {
        voice.stop()
        voice.clearNote()
        stopReading()
        voice.onSpeechEnding = nil
        voice.onUtterance = nil
        voice.onKeep = nil
        voice.onPlaybackPause = nil
        voice.onPlaybackStop = nil
    }
}

struct PhoneInputWave: View {
    let level: Double
    var active = true
    var scrolling = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Group {
            if !reduceMotion {
                PhoneScrollingWave(level: active ? min(1, max(0, level)) : 0, centered: !scrolling)
            } else {
                // Interactive voice stays in place; only amplitude changes.
                PhoneWaveBars(level: active ? min(1, max(0, level)) : 0)
                    .fill(.green.opacity(0.48))
                    .opacity(active ? 1 : 0)
                    .animation(reduceMotion ? nil : .easeOut(duration: active ? 0.10 : 0.24), value: level)
                    .animation(reduceMotion ? nil : .easeOut(duration: 0.24), value: active)
            }
        }
        .accessibilityHidden(true)
        .allowsHitTesting(false)
    }
}

private struct PhoneWaveBars: Shape {
    var level: Double
    var animatableData: Double {
        get { level }
        set { level = newValue }
    }

    func path(in rect: CGRect) -> Path {
        var path = Path()
        let count = max(1, Int(rect.width / 4))
        for index in 0..<count {
            let x = rect.minX + Double(index) * 4 + 1
            let position = Double(index) / Double(count)
            let envelope = abs(sin(position * .pi * 3.5) * cos(position * .pi * 2))
            let height = min(rect.height, 2 + rect.height * envelope * min(1, max(0, level) * 2))
            let bar = CGRect(x: x, y: rect.midY - height / 2, width: 2, height: height)
            path.addRoundedRect(in: bar, cornerSize: CGSize(width: 1, height: 1))
        }
        return path
    }
}

/// Dictation leaves a short amplitude history moving from left to right.
/// Sampling is visual only; the microphone and recognition cadence are unchanged.
private struct PhoneScrollingWave: View {
    let level: Double
    let centered: Bool
    @State private var targetLevel = 0.0
    @State private var samples: [Sample] = []

    private struct Sample {
        let time: Date
        let level: Double
    }

    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 60)) { timeline in
            Canvas { context, size in
                for sample in samples {
                    // New samples enter on the left; elapsed time moves them right.
                    let distance = timeline.date.timeIntervalSince(sample.time) * 100
                    let x = centered ? size.width / 2 + distance : distance
                    guard x >= 0, x < size.width else { continue }
                    guard sample.level > 0.02 else { continue }
                    let height = max(2, size.height * sample.level)
                    let bar = CGRect(x: x, y: (size.height - height) / 2, width: 2, height: height)
                    let edge = min(1, max(0, (size.width - x) / 12))
                    if centered {
                        let mirror = bar.offsetBy(dx: -2 * distance, dy: 0)
                        context.fill(Path(roundedRect: mirror, cornerRadius: 1), with: .color(.green.opacity(0.48 * edge)))
                    }
                    context.fill(Path(roundedRect: bar, cornerRadius: 1),
                                 with: .color(.green.opacity(0.48 * edge)))
                }
            }
        }
        .onChange(of: level, initial: true) { _, value in targetLevel = value }
        .task {
            var displayed = targetLevel
            while !Task.isCancelled {
                // Gentle attack/release prevents spikes while retaining speech rhythm.
                displayed += (targetLevel - displayed) * (targetLevel > displayed ? 0.55 : 0.25)
                samples.append(Sample(time: .now, level: min(1, max(0, displayed))))
                if samples.count > 512 { samples.removeFirst(samples.count - 512) }
                do { try await Task.sleep(for: .milliseconds(65)) } catch { return }
            }
        }
    }
}


private struct PhoneVoiceMeasurement: Encodable {
    let turn: String
    let recorded: Date
    let build: String
    let inferenceRoute: String
    let submittedMS: Int64?
    let acceptedMS: Int64?
    let speechRequestedMS: Int64
    let firstPCMMS: Int64?
    let milliseconds: Int64
    let volume: Float
    let outputs: [String]
}
