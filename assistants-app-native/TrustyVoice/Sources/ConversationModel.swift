import Foundation
import Observation
import TrustyVoiceKit

/// One completed or cut turn of the user. Its `id` stays the same while it waits, is sent or is held.
struct Draft: Identifiable, Equatable {
    let id = UUID()
    let date = Date.now
    /// The user may change it while the turn is held as a card.
    var text: String
    var mayBeEcho = false
    var repeatsReply = false
    var isComplete = true
    /// It was sent, or may have been, and no answer came. Only the user can send it again.
    var wasSent = false
    /// Why the last attempt to send it was refused, and what to do instead.
    var refusal: String?

    var canSend: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    /// Whether nothing speaks against sending it without a tap.
    var isCertain: Bool { isComplete && !mayBeEcho && !repeatsReply && canSend }
}

/// One line of the conversation that was sent or answered. The user's line has the `id` of its turn.
struct Message: Identifiable, Equatable {
    /// `localTest`: the app itself made the reply, no assistant.
    enum Author { case user, reply, localTest }
    var id = UUID()
    let author: Author
    let text: String
}

/// Why: the owner talks without touching the phone, and nothing doubtful, old or stopped may be sent.
/// What: a turn is in one place at a time: `waiting`, being answered, or `drafts`. A certain turn that comes
/// while the microphone is open goes to `waiting`; every other one becomes a card in `drafts`, and only a tap on
/// Send moves a card to `waiting`. `answerNext` is the only way to the reply source. It takes one turn out of
/// `waiting` once the turn before it is answered and that reply is over, and only while the package's run goes on.
/// The end of a run turns what still waits into cards. Stop and `answerLimit` give up on an answer: the turn
/// becomes a card, and an answer that comes later is ignored. A `ReplyFailure` decides what the card says and
/// whether listening ends.
/// A run may first wait for the wake phrase. One tap starts one wait: after the end of the wait, or of the
/// conversation that follows it, the microphone stays closed until the next tap.
/// Test: `ConversationModelTests`, `WakeModelTests`; `eachCertainTurnIsSentOnceAndNoOther` proves the sending rule.
@MainActor @Observable
final class ConversationModel {
    enum Activity: Equatable { case idle, waiting, listening, speaking, replyPaused }

    /// The silence that ends and so sends a turn. Longer than the package's 1.35 s, because no tap corrects a
    /// turn that was cut in a pause for thought. To be tuned on a real iPhone; keep it under 2.5 s.
    nonisolated static let turnSilence = Duration.milliseconds(1_800)

    /// The longest wait for one answer. The Mac app gives a chat request 300 s too, so an assistant that uses tools
    /// is not given up on while it still works. Stop ends the wait at once.
    nonisolated static let answerLimit = Duration.seconds(300)

    nonisolated static let wakePhrase = WakePhrase.heyTrusty
    nonisolated static let wakePhraseKey = "usesWakePhrase"

    /// Whether the screen offers to wait for the wake phrase. Off until the user turns it on. It opens nothing.
    var usesWakePhrase: Bool { didSet { defaults.set(usesWakePhrase, forKey: Self.wakePhraseKey) } }
    /// The run began with a wait, so nobody touches the screen, and iOS would lock it and end the run.
    var keepsScreenOn: Bool { beganWithWait && microphone.state.isRunning }
    private var beganWithWait = false
    /// The turns that are held until the user sends or discards them, the oldest first.
    var drafts: [Draft] = []
    /// The turns that are sent as soon as it is their turn.
    private(set) var waiting: [Draft] = []
    private(set) var messages: [Message] = []
    /// The words of the turn that the user is speaking.
    private(set) var liveText = ""
    private(set) var activity = Activity.idle
    /// A reply is being written or handed to the voice.
    private(set) var isAnswering = false
    private(set) var notices: [Notice] = []
    let microphone = MicrophoneRun()
    var replyNotice: String { replies.notice }
    @ObservationIgnored let service: any ConversationService
    @ObservationIgnored private let replies: any ReplySource
    @ObservationIgnored private let limit: Duration
    @ObservationIgnored private let defaults: UserDefaults
    /// The voice has a reply, and its `replyEnded` has not come.
    @ObservationIgnored private var isReplying = false
    /// Counts the starts. A reply is never spoken in a later run than the one of its turn.
    @ObservationIgnored private var run = 0
    @ObservationIgnored private var answering: Task<Void, Never>?
    /// Counts the calls of `answerNext` and the answers given up on, so that a late answer finds out.
    @ObservationIgnored private var attempt = 0
    /// The turn that the reply source has.
    @ObservationIgnored private var asked: Draft?

    init(service: any ConversationService, replies: any ReplySource, answerLimit: Duration = ConversationModel.answerLimit,
         defaults: UserDefaults = .standard) {
        self.service = service
        self.replies = replies
        limit = answerLimit
        self.defaults = defaults
        usesWakePhrase = defaults.bool(forKey: Self.wakePhraseKey)
    }

    // MARK: Taps

    func start() { start(waitingFor: nil) }

    /// Waits for the wake phrase, then goes on as after `start`. A locked Mac is unlocked first.
    func startWaiting() {
        guard usesWakePhrase else { return }
        start(waitingFor: Self.wakePhrase)
    }

    private func start(waitingFor phrase: WakePhrase?) {
        guard !microphone.state.isRunning else { return }
        notices = []
        run += 1
        beganWithWait = phrase != nil
        microphone.start(prepare: { [replies] in try await replies.prepare() },
                         open: { [service] in try await service.start(waitingFor: phrase) },
                         stop: { [service] in _ = await service.stop() },
                         handle: { [weak self] in self?.handle($0) },
                         failed: { [weak self] in self?.failed($0) })
    }

    func stop(because cause: String = "Stop was tapped") async {
        if microphone.state.isRunning { giveUp() }
        holdWaiting()
        await microphone.stop(because: cause)
    }

    /// The user may not have caused it: a call, for example, can put the app in the background.
    func leaveScreen() async {
        let wasWaiting = activity == .waiting, count = notices.count
        await stop(because: "the app left the screen")
        // An interruption has its own message.
        guard wasWaiting, notices.count == count else { return }
        notices.append(Notice("The app left the screen, so it no longer waits for “\(Self.wakePhrase.title)”."))
    }

    func stopReply() async { await service.stopReply() }

    /// Sends one card after the turns that already wait. A reply that is still being spoken makes room.
    func send(_ id: Draft.ID) async {
        guard let index = drafts.firstIndex(where: { $0.id == id }), drafts[index].canSend else { return }
        waiting.append(drafts.remove(at: index))
        if microphone.state == .open, !isAnswering { await service.stopReply() }
        answerNext()
        await answering?.value
    }

    func discard(_ id: Draft.ID) { drafts.removeAll { $0.id == id } }

    func dismiss(_ notice: Notice) { notices.removeAll { $0.id == notice.id } }

    // MARK: Sending

    /// Answers the turns that wait, one after the other. A second call finds `isAnswering` set.
    private func answerNext() {
        guard !isAnswering, !isReplying, !waiting.isEmpty else { return }
        isAnswering = true
        attempt += 1
        answering = Task { [attempt, run] in
            await answerFirst(attempt, in: run)
            guard attempt == self.attempt else { return }
            isAnswering = false
            answerNext()
        }
    }

    private func answerFirst(_ attempt: Int, in run: Int) async {
        // The package can be over before `ended` arrives. Without an open microphone only a tapped card waits.
        if microphone.state == .open, await !service.isRunning { holdWaiting() }
        // A stop in the meantime has made cards of the turns.
        guard attempt == self.attempt, !waiting.isEmpty else { return }
        let turn = waiting.removeFirst()
        asked = turn
        let text = turn.text.trimmingCharacters(in: .whitespacesAndNewlines)
        messages.append(Message(id: turn.id, author: .user, text: text))
        let timer = Task { [weak self, limit] in
            do { try await Task.sleep(for: limit) } catch { return }
            self?.limitReached(attempt)
        }
        let answer: Result<Reply, any Error>
        do { answer = .success(try await replies.reply(to: text)) } catch { answer = .failure(error) }
        timer.cancel()
        guard attempt == self.attempt else {
            // Given up on. Only now it is known whether the turn had left.
            if case .failure(let error as any ReplyFailure) = answer, !error.wasSent,
               let index = drafts.firstIndex(where: { $0.id == turn.id }) { drafts[index].wasSent = turn.wasSent }
            return
        }
        asked = nil
        switch answer {
        case .failure(let error): await failed(turn, error)
        case .success(let reply):
            messages.append(Message(author: reply.isLocalTest ? .localTest : .reply, text: reply.text))
            await speak(reply.text, in: run)
        }
    }

    private func failed(_ turn: Draft, _ error: any Error) async {
        let failure = error as? any ReplyFailure
        holdUnanswered(turn, wasSent: failure?.wasSent ?? true, refusal: failure?.refusal)
        if failure?.refusal == nil { notices.append(Notice(error)) }
        guard failure?.endsListening == true else { return }
        holdWaiting()
        guard microphone.state.isRunning else { return }
        // In its own task: the stop cancels this one. `isAnswering` stays set until the stop, so no turn is sent.
        await Task { await stop(because: "the connection to the Mac was lost or locked") }.value
    }

    private func speak(_ reply: String, in run: Int) async {
        guard run == self.run, microphone.state == .open else { return }
        // Before the call: `replyEnded` can come before `speak` returns.
        isReplying = true
        do { try await service.speak(reply) } catch {
            if run == self.run { isReplying = false }
            // After a stop in the meantime the reply is on the screen.
            if error as? ConversationError != .notRunning { notices.append(Notice(error)) }
        }
    }

    private func limitReached(_ attempt: Int) {
        guard attempt == self.attempt else { return }
        giveUp()
        notices.append(Notice("No answer came in \(limit.formatted(.units(width: .wide)))."))
        answerNext()
    }

    /// Frees the queue at once, whether or not the reply source reacts to the cancelled task.
    private func giveUp() {
        attempt += 1
        answering?.cancel()
        isAnswering = false
        if let asked { holdUnanswered(asked, wasSent: true) }
        asked = nil
    }

    private func holdUnanswered(_ turn: Draft, wasSent: Bool, refusal: String? = nil) {
        messages.removeAll { $0.id == turn.id }
        var card = turn
        // An earlier attempt may have been sent.
        card.wasSent = turn.wasSent || wasSent
        card.refusal = refusal
        hold(card)
    }

    /// Keeps a turn as a card, in the order in which the turns were spoken.
    private func hold(_ turn: Draft) {
        drafts.insert(turn, at: drafts.firstIndex { $0.date > turn.date } ?? drafts.endIndex)
    }

    private func holdWaiting() {
        waiting.forEach(hold)
        waiting = []
    }

    // MARK: Events

    private func handle(_ event: ConversationEvent) {
        switch event {
        case .microphone(let isOpen):
            // `ended` tells whether it was closed.
            if isOpen { microphone.opened() }
        case .waiting:
            // Also when the recognizer takes the phrase back: those words were not for the app.
            liveText = ""
            activity = .waiting
        case .listening:
            activity = .listening
        case .text(let words):
            liveText = words
        case .turn(let turn):
            liveText = ""
            let draft = Draft(text: turn.text, mayBeEcho: turn.mayBeEcho, repeatsReply: turn.repeatsReply,
                              isComplete: turn.isComplete)
            // After a stop the package can still deliver a turn.
            guard draft.isCertain, microphone.state == .open else { hold(draft); return }
            waiting.append(draft)
            answerNext()
        case .speaking:
            activity = .speaking
        case .replyResumed:
            // What was heard was nobody, or the reply itself.
            liveText = ""
            activity = .speaking
        case .replyPaused:
            activity = .replyPaused
        case .replyPartFailed(let failure):
            notices.append(Notice("Not spoken: “\(failure.text)” (\(Self.reason(failure.reason)))"))
        case .replyEnded(let outcome):
            if activity != .idle { activity = .listening }
            if let text = Self.message(outcome.end) { notices.append(Notice(text)) }
            // When the conversation is over, `ended` follows, and what waits is not sent.
            guard outcome.end != .conversationEnded else { return }
            isReplying = false
            answerNext()
        case .recognitionFailed(let error):
            notices.append(Notice(error))
        case .ended(let outcome):
            finish()
            if let error = outcome.error { notices.append(Notice(error)) }
            if let error = outcome.releaseError { notices.append(Notice(error)) }
            microphone.closed(isReleased: outcome.releaseError == nil, cause: outcome.error)
        }
    }

    private func failed(_ error: any Error) {
        finish()
        notices.append(Notice(error))
    }

    /// Turns that wait, and words that never became a turn, stay as cards.
    private func finish() {
        activity = .idle
        isReplying = false
        holdWaiting()
        if !liveText.isEmpty { hold(Draft(text: liveText, isComplete: false)) }
        liveText = ""
    }

    private static func reason(_ reason: SpeechPartFailure.Reason) -> String {
        switch reason {
        case .timedOut: "the voice took too long"
        case .noAudio: "the voice made no sound"
        case .failed(let cause): cause.message
        }
    }

    /// Nil for an end that the user caused or expects.
    private static func message(_ end: ReplyOutcome.End) -> String? {
        switch end {
        case .finished, .interruptedByUser, .replaced, .stopped, .conversationEnded: nil
        case .gaveUp: "The reply stopped: too many parts could not be spoken."
        case .playbackFailed(let cause): "The reply stopped: \(cause.message)"
        }
    }
}
