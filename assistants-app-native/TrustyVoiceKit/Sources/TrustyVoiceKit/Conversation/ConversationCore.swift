import Accelerate
import Foundation

/// Why: every rule about turns, interruptions and time can be tested without threads, sleeps or audio.
/// What: the state of one conversation. `VoiceConversation` calls it on one queue with the current time,
/// then carries out its commands and passes on its events. The rules for a reply are in
/// `ConversationCore+Reply.swift`, those for a wake phrase in `ConversationCore+Waiting.swift`.
/// Test: `ConversationCoreTests`, `BargeInTests`, `WakeWaitTests`
final class ConversationCore {
    enum Limit {
        /// The words of a turn that ended in silence are here already, and the answer waits.
        static let lastWords = Duration.milliseconds(350)
        /// Sound from before the pause that is kept: the start of the user's first word.
        static let lead = Duration.milliseconds(300)
        /// The sound kept when an echo is over; a soft first word may be in it.
        static let afterEcho = Duration.milliseconds(600)
    }

    enum Phase: Equatable {
        case authorizing(since: Duration)
        case opening(since: Duration)
        case awaitingAudio(since: Duration)
        /// Only the wake phrase counts.
        case waiting
        case listening
        /// The turn's audio is closed; its last words may still come.
        case finishing(since: Duration)
        case speaking
        /// The reply is paused; words other than its own end it.
        case probing
        case releasing(since: Duration)
        case ended
    }

    /// What the caller must do, in this order.
    enum Command: Equatable {
        case fetch(UUID, String)
        case cancelFetch
        case play(reply: UUID, [Float])
        case pausePlayer, resumePlayer, stopPlayer
    }

    let sampleRate: Double
    private let turnSilence: Duration
    /// Nil when the conversation starts without one.
    let phrase: WakePhrase?
    /// Whether a turn with these words leaves a reply that has not played alone.
    private let keepsReply: @Sendable (String) -> Bool
    private let recognizer: any DictationRecognizer
    /// Brings a request's reports back to the queue, as calls of `recognized`.
    private let report: @Sendable (UUID, RecognitionEvent) -> Void
    /// The delays of the current audio route.
    let latency: () -> VoiceLatency
    /// The output of the last tick, and an order to look again.
    let output: () -> VoiceOutput

    /// True while the audio of the run before this one is still closing.
    private var earlierAudioIsOpen: Bool
    /// Ended before its own audio was opened, so only the earlier audio is waited for.
    private(set) var endedUnopened = false

    var phase: Phase
    var reply: ReplyCore?
    /// True from the first audio of `reply`.
    var replyIsPlaying = false
    /// The reply's first audio, while the user is still speaking.
    var pendingSpeech: [[Float]] = []
    var pendingSince: Duration?
    var gate = VoicedGate()
    /// The newest sound while the reply plays.
    var lead: [(samples: [Float], at: Duration)] = []
    /// Set from the pause of a reply to the end of the turn that interrupted it.
    var bargeIn: BargeIn?
    /// The last result of the probe that matched the reply.
    private var rejected: RecognitionResult?
    /// The last voice while listening.
    private var voiceAt: Duration?
    /// Set from the wake phrase to the end of the turn that it began.
    var isAddressed = false
    /// Set from the wake phrase until a final result holds it or the first turn is handed out, also across a reply.
    var isUnconfirmed = false
    /// While waiting: the running request began inside a sentence, so its start proves nothing.
    var isMidSentence = false
    var transcript = DictationTranscript()
    var feed = RecognitionFeed()
    private var requestID = UUID()
    var requestBegan = Duration.zero
    /// When the last result with text came, and when the words last changed.
    var heardAt: Duration?
    var changedAt: Duration?
    /// Set from the end of a reply to the end of the turn after it.
    private var echo: ReplyEcho?
    private var lastReply = ""
    /// The newest sound after a reply or while waiting.
    private(set) var recent: [(samples: [Float], at: Duration)] = []
    /// Sound that arrived while a turn waited for its last words; it belongs to the next turn.
    private(set) var held: [(samples: [Float], at: Duration)] = []
    private var microphoneIsOpen = false
    private var error: ConversationError?
    private var releaseError: ConversationError?
    private var events: [ConversationEvent] = []
    private var commands: [Command] = []

    init(now: Duration, sampleRate: Double, recognizer: any DictationRecognizer, earlierAudioIsOpen: Bool = false,
         turnSilence: Duration = VoiceConversation.defaultTurnSilence, phrase: WakePhrase? = nil,
         keepsReply: @escaping @Sendable (String) -> Bool = { _ in false },
         output: @escaping () -> VoiceOutput = { VoiceOutput() },
         latency: @escaping () -> VoiceLatency, report: @escaping @Sendable (UUID, RecognitionEvent) -> Void) {
        phase = .authorizing(since: now)
        self.earlierAudioIsOpen = earlierAudioIsOpen
        self.sampleRate = sampleRate
        self.turnSilence = turnSilence
        self.phrase = phrase
        self.keepsReply = keepsReply
        self.recognizer = recognizer
        self.latency = latency
        self.output = output
        self.report = report
    }

    /// True once the caller must close the microphone and then call `released`.
    var isOver: Bool {
        switch phase {
        case .releasing, .ended: true
        default: false
        }
    }

    func send(_ event: ConversationEvent) { events.append(event) }
    func order(_ command: Command) { commands.append(command) }

    func takeEvents() -> [ConversationEvent] {
        defer { events = [] }
        return events
    }

    func takeCommands() -> [Command] {
        defer { commands = [] }
        return commands
    }

    // MARK: Start

    func authorized(at now: Duration) {
        guard case .authorizing = phase else { return }
        phase = .opening(since: now)
    }

    /// The microphone is open. Call it before the first `heard`.
    func opened(at now: Duration) {
        // It can also open after a stop, for the moment until it is closed.
        if case .releasing = phase { reportMicrophone(isOpen: true) }
        guard case .opening = phase else { return }
        reportMicrophone(isOpen: true)
        phase = .awaitingAudio(since: now)
        beginRequest(at: now)
    }

    // MARK: Audio

    func heard(_ event: DictationAudioEvent, at now: Duration) {
        switch event {
        case .samples(let samples): hear(samples, at: now)
        case .releaseFailed(let error): releaseError = .listening(.audio(error))
        case .ended: fail(.listening(.microphoneStopped), at: now)
        case .failed(let error): fail(.wrap(error), at: now)
        }
    }

    private func hear(_ samples: [Float], at now: Duration) {
        guard !samples.isEmpty else { return }
        let length = Duration.nanoseconds(samples.count * 1_000_000_000 / Int(StreamingCapture.sampleRate))
        let rms = vDSP.rootMeanSquare(samples)
        switch phase {
        case .awaitingAudio:
            feed.append(samples, at: now)
            keep(samples, at: now)
            listenIfAudioArrived(at: now)
        case .waiting:
            feed.append(samples, at: now)
            keep(samples, at: now)
        case .listening:
            echo?.heard(rms: rms, from: now - length)
            bargeIn?.heard(rms: rms, length: length, at: now)
            if VoicedGate.isVoice(rms) { voiceAt = now }
            feed.append(samples, at: now)
            keep(samples, at: now)
        case .finishing:
            held.append((samples, now))
        case .speaking:
            lead.append((samples, now))
            lead.removeAll { now - $0.at >= Limit.lead }
            if gate.passes(rms: rms, length: length) { pauseReply(at: now) }
        case .probing:
            bargeIn?.heard(rms: rms, length: length, at: now)
            feed.append(samples, at: now)
        case .authorizing, .opening, .releasing, .ended:
            break
        }
    }

    private func keep(_ samples: [Float], at now: Duration) {
        guard echo != nil || isWaiting else { return }
        recent.append((samples, now))
        recent.removeAll { now - $0.at >= Limit.afterEcho }
    }

    private func listenIfAudioArrived(at now: Duration) {
        guard case .awaitingAudio(let since) = phase else { return }
        switch feed.arrival {
        case .nothing: return
        case .silence: guard now - since >= DictationCore.Limit.silence else { return }
        case .signal: break
        }
        phase = phrase == nil ? .listening : .waiting
        send(phrase == nil ? .listening : .waiting)
    }

    // MARK: Recognition

    func recognized(_ id: UUID, _ event: RecognitionEvent, at now: Duration) {
        guard id == requestID else { return }
        switch phase {
        case .awaitingAudio, .waiting, .listening, .finishing, .probing: break
        case .authorizing, .opening, .speaking, .releasing, .ended: return
        }
        switch event {
        case .result(let result):
            if !result.text.isEmpty { observe(result, at: now) }
            // The words can have made a new request.
            if result.isFinal, id == requestID { requestEnded(at: now) }
        case .ended:
            requestEnded(at: now)
        case .failed(let error):
            recognitionFailed(.wrap(DictationError.recognition(error)), at: now)
        }
    }

    private func observe(_ result: RecognitionResult, at now: Duration) {
        if isWaiting { observeWaiting(result, at: now); return }
        if case .probing = phase {
            guard let reply, !ReplyEcho.matches(result.text, reply: reply.text) else {
                bargeIn?.noteRejected(HeardText(text: result.text).words.count)
                rejected = result
                return
            }
            // The running request goes on, so the words are the start of the user's turn.
            lastReply = reply.text
            endReply(.interruptedByUser)
            phase = .listening
            send(.listening)
        }
        feed.noteText()
        echo?.noteText(at: now)
        let old = words
        note(result, at: now)
        if withdrawsPhrase(at: now) { return }
        confirmPhrase(with: result)
        bargeIn?.noteWords(HeardText(text: words).words.count)
        guard words != old else { return }
        changedAt = now
        send(.text(words))
    }

    func note(_ result: RecognitionResult, at now: Duration) {
        let paused = heardAt.map { now - $0 >= DictationTranscript.pause } ?? false
        heardAt = now
        transcript.observe(result, paused: paused, reported: (now - requestBegan) / .seconds(1))
    }

    private func requestEnded(at now: Duration) {
        if isWaiting { waitingRequestEnded(at: now); return }
        transcript.closeRequest()
        switch phase {
        case .finishing: finishTurn(at: now)
        case .probing: resumeReply(at: now)
        default:
            feed.requestEnded()
            beginRequest(at: now)
        }
    }

    private func recognitionFailed(_ error: ConversationError, at now: Duration) {
        switch phase {
        case .finishing:
            // The words stay; the next request shows whether the failure lasts.
            send(.recognitionFailed(error))
            finishTurn(failed: true, at: now)
        case .probing:
            send(.recognitionFailed(error))
            resumeReply(at: now)
        default: fail(error, at: now)
        }
    }

    func beginRequest(at now: Duration) {
        let id = UUID()
        requestID = id
        requestBegan = now
        do {
            let request = try recognizer.begin { [report] in report(id, $0) }
            feed.replace(with: request)?.cancel()
        } catch {
            recognitionFailed(.wrap(DictationError.recognition(error)), at: now)
        }
    }

    /// Ends recognition without a result and forgets the words and all that is known about them.
    func dropRecognition() {
        requestID = UUID()
        feed.cancel()
        feed = RecognitionFeed()
        transcript = DictationTranscript()
        isAddressed = false
        isMidSentence = false
        heardAt = nil
        changedAt = nil
        recent = []
        held = []
        voiceAt = nil
        echo = nil
        bargeIn = nil
        rejected = nil
    }

    func feedRecognizer(_ samples: [Float], at time: Duration) { feed.append(samples, at: time) }

    // MARK: Turns

    /// The microphone is open again, right after a reply.
    func listen(after reply: String, at now: Duration) {
        dropRecognition()
        lastReply = reply
        echo = ReplyEcho(ended: now)
        phase = .listening
        beginRequest(at: now)
        if phase == .listening { send(.listening) }
    }

    /// The reply ended while it was paused for the user, whose first words are already with the recognizer.
    /// `bargeIn` goes on marking them. Words that matched the reply may be an answer, so they count now.
    func listenOn(after reply: String, at now: Duration) {
        lastReply = reply
        phase = .listening
        send(.listening)
        if let rejected { observe(rejected, at: now) }
    }

    /// Hands out the words and hears the next turn.
    private func finishTurn(failed: Bool = false, at now: Duration) {
        let next = held
        // The user may go on at once: a waiting reply gives the next turn its own time to begin.
        pendingSince = nil
        deliverTurn(failed: failed)
        dropRecognition()
        phase = .listening
        beginRequest(at: now)
        for sound in next { hear(sound.samples, at: sound.at) }
    }

    /// The words of the turn so far, without the wake phrase. While waiting there are none.
    var words: String {
        if isWaiting { return "" }
        return isAddressed ? phrase?.remainder(of: transcript.words) ?? "" : transcript.words
    }

    var hasWords: Bool { !words.isEmpty }

    /// True while the user is speaking or a turn waits for its last words. Noise without words counts
    /// only as a recent voice, and words that no longer change stop counting.
    func userIsSpeaking(at now: Duration) -> Bool {
        if case .finishing = phase { return true }
        if let changedAt { return now - changedAt < .seconds(3) }
        return voiceAt.map { now - $0 < BargeIn.silence } ?? false
    }

    /// Sends the words so far, if there are any. A complete and certain turn ends a reply that has not played: it
    /// answers what the user has since corrected. Its end comes first, so the caller can answer the turn at once.
    /// With words that `keepsReply` names the reply stays and plays after the turn.
    func deliverTurn(failed: Bool = false) {
        let words = self.words
        let isComplete = if case .finishing = phase { !failed && !isUnconfirmed } else { false }
        guard !words.isEmpty else { return }
        let turn = VoiceTurn(text: words, mayBeEcho: mayBeEcho,
                             repeatsReply: (echo != nil || bargeIn != nil) && ReplyEcho.matches(words, reply: lastReply),
                             isComplete: isComplete)
        let isCertain = turn.isComplete && !turn.mayBeEcho && !turn.repeatsReply
        if isCertain, !replyIsPlaying, !keepsReply(words) { endReply(.replaced) }
        send(.turn(turn))
        echo = nil
        bargeIn = nil
        isAddressed = false
        isUnconfirmed = false
        transcript = DictationTranscript()
    }

    private var mayBeEcho: Bool {
        if let bargeIn { return !bargeIn.isUser }
        return echo?.isPossible(latency: latency().input) ?? false
    }

    // MARK: Time

    /// Call often; every time limit is checked here.
    func tick(at now: Duration) {
        switch phase {
        case .authorizing(let since):
            if now - since >= DictationCore.Limit.permission { fail(.listening(.permissionTimedOut), at: now) }
        case .opening(let since):
            if now - since >= DictationCore.Limit.opening { fail(.listening(.microphoneDidNotStart), at: now) }
        case .awaitingAudio(let since):
            listenIfAudioArrived(at: now)
            if case .awaitingAudio = phase, now - since >= DictationCore.Limit.firstAudio {
                fail(.listening(.noAudio), at: now)
            }
        case .waiting:
            tickWaiting(at: now)
        case .listening:
            tickListening(at: now)
        case .finishing(let since):
            if now - since >= Limit.lastWords { finishTurn(at: now) }
        case .speaking:
            break
        case .probing:
            if bargeIn?.isFalseAlarm(at: now) != false { resumeReply(at: now) }
        case .releasing(let since):
            if now - since >= DictationCore.Limit.release { released(DictationError.microphoneDidNotStop) }
        case .ended:
            break
        }
        tickReply(at: now)
    }

    private func tickListening(at now: Duration) {
        if echo?.settle(at: now) == true {
            let kept = recent
            beginRequest(at: now)
            for sound in kept { feed.append(sound.samples, at: sound.at) }
            return
        }
        if let changedAt, hasWords, now - max(changedAt, feed.voiced ?? changedAt) >= turnSilence {
            phase = .finishing(since: now)
            feed.endAudio()
            return
        }
        let age = now - requestBegan
        let quiet = feed.voiced.map { now - $0 > DictationCore.Limit.quiet } ?? true
        if age > DictationCore.Limit.rollover || (age > DictationCore.Limit.quietRollover && quiet) {
            transcript.closeRequest()
            beginRequest(at: now)
        }
    }

    // MARK: End

    func stop(at now: Duration) { end(nil, at: now) }

    func fail(_ error: ConversationError, at now: Duration) {
        // Also when the run is over: a start can fail after a stop or after its time limit.
        if let failure = error.releaseFailure { releaseError = failure }
        guard !isOver else { return }
        end(error, at: now)
    }

    private func end(_ error: ConversationError?, at now: Duration) {
        guard !isOver else { return }
        self.error = error
        endReply(.conversationEnded)
        deliverTurn()
        dropRecognition()
        if case .authorizing = phase { endedUnopened = true }
        if endedUnopened, !earlierAudioIsOpen {
            // Nothing is open, and the permission question may stay unanswered.
            sendOutcome()
        } else {
            phase = .releasing(since: now)
        }
    }

    func earlierAudioClosed() {
        earlierAudioIsOpen = false
        if endedUnopened { released(nil) }
    }

    /// The microphone is closed. `error` is why its audio session could not be released.
    func released(_ error: (any Error)?) {
        guard case .releasing = phase else { return }
        if let error { releaseError = .wrap(error) }
        sendOutcome()
    }

    /// Ends without an outcome.
    func abandon() {
        endReply(.conversationEnded)
        dropRecognition()
        phase = .ended
    }

    private func reportMicrophone(isOpen: Bool) {
        guard isOpen != microphoneIsOpen else { return }
        microphoneIsOpen = isOpen
        send(.microphone(isOpen: isOpen))
    }

    private func sendOutcome() {
        phase = .ended
        // After a failed or late release it may still be open; the outcome says so.
        if releaseError == nil { reportMicrophone(isOpen: false) }
        send(.ended(ConversationOutcome(error: error, releaseError: releaseError)))
    }
}
