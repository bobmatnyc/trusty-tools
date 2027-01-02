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
    /// It was held, and the user sent it with a tap. So it is no new speech.
    var wasTapped = false

    var canSend: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    /// The `refusal` of a turn that `HeldTurn` matches and that came before the answer.
    static let saidEarly = "Not sent: said before the question"
    /// Whether nothing speaks against sending it without a tap.
    var isCertain: Bool { isComplete && !mayBeEcho && !repeatsReply && canSend }
}

/// One line of the conversation that was sent or answered. The user's line has the `id` of its turn.
struct Message: Identifiable, Equatable {
    enum Author { case user, reply }
    var id = UUID()
    let author: Author
    let text: String
    /// An answer that is not spoken, because the user finished another turn before it was heard.
    var isReplaced = false
    /// The sound ended too early or has a gap.
    var isPartlySpoken = false

    static let partNote = "Part was not spoken. Read it above."
    static let replacedNote = "Not spoken, because you went on. An action already started for it is not undone."
}

/// Why: the owner talks without touching the phone, and nothing doubtful, old or stopped may be sent.
/// What: a turn is in one place at a time: `waiting`, being answered, or `drafts`. A certain turn that comes
/// while the microphone is open goes to `waiting`; every other one becomes a card in `drafts`, and only a tap on
/// Send moves a card to `waiting`. `answerNext` is the only way to the reply source. It takes one turn out of
/// `waiting` once the turn before it is answered and that reply is over, and only while the package's run goes on.
/// The end of a run turns what still waits into cards. Stop and `answerLimit` give up on an answer: the turn
/// becomes a card, and an answer that comes later is ignored. A `ReplyFailure` decides what the card says and
/// whether listening ends. It also ends as soon as the link to the Mac is lost, by a lock, a removed pairing or an ended session.
/// An answer that Marin did not speak, or not to its end, stays as text with a message. Only a tap on its button gives
/// it to the voice again; the assistant gets no new turn. New speech takes its place.
/// New speech replaces an answer that has not begun to play: it is shown and not spoken. The next turn still leaves
/// only after that answer, because the Mac would run both turns and could take them in the other order.
/// A `HeldTurn` before that answer is no reply to it: it becomes a card and replaces nothing. The package follows
/// the same rule (`keepsReply`), because it ends a reply before the app sees the words.
/// A run may first wait for the wake phrase. One tap starts one wait: after the end of the wait, or of the
/// conversation that follows it, the microphone stays closed until the next tap.
/// Test: `ConversationModelTests`, `ReplacedAnswerTests`, `VoiceRetryTests`, `WakeModelTests`;
/// `eachCertainTurnIsSentOnceAndNoOther` proves the sending rule.
@MainActor @Observable
final class ConversationModel {
    enum Activity: Equatable { case idle, waiting, listening, speaking, replyPaused }

    /// The silence that ends and so sends a turn. Longer than the package's 1.35 s, because no tap corrects a
    /// turn that was cut in a pause for thought. To be tuned on a real iPhone; keep it under 2.5 s.
    nonisolated static let turnSilence = Duration.milliseconds(1_800)

    /// The longest wait for one answer. The Mac app gives a chat request 300 s too, so an assistant that uses tools
    /// is not given up on while it still works. Stop ends the wait at once.
    nonisolated static let answerLimit = Duration.seconds(300)

    nonisolated static let lockedText = "The connection to your Mac was locked, so the conversation has ended. Start asks you to unlock it."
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
    /// Whether Marin is the voice that speaks now, or that would speak the next answer.
    var speaksWithMarin: Bool { isReplying ? whole != nil : marin.isOn }
    let microphone = MicrophoneRun()
    var replyNotice: String { replies.notice }
    /// The voice has the answer, and its first sound has not come.
    var isPreparingVoice: Bool { hasSilentAnswer }
    @ObservationIgnored let service: any ConversationService
    @ObservationIgnored private let replies: any ReplySource
    /// Whether Marin speaks. A change counts from the next answer on.
    let marin: MarinSetting
    @ObservationIgnored private let voice: AnswerVoice?
    /// The last answer that the voice got, if Marin got it: as one part.
    private var whole: Message.ID?
    /// What to say about that answer once it is over. Its sound before a break still plays.
    @ObservationIgnored private var failure: Notice?
    /// The answer that the voice gets as soon as this run listens.
    @ObservationIgnored private var toRepeat: Message.ID?
    @ObservationIgnored private let limit: Duration
    @ObservationIgnored private let defaults: UserDefaults
    /// The voice has a reply, and its `replyEnded` has not come.
    private var isReplying = false
    /// This run ends, by a stop or because the link to the Mac is lost. Its message, if any, is there or follows.
    @ObservationIgnored private var isEnding = false
    /// Counts the starts. A reply is never spoken in a later run than the one of its turn.
    @ObservationIgnored private var run = 0
    @ObservationIgnored private var answering: Task<Void, Never>?
    /// Counts the calls of `answerNext` and the answers given up on, so that a late answer finds out.
    @ObservationIgnored private var attempt = 0
    /// The turn that the reply source has.
    @ObservationIgnored private var asked: Draft?

    init(service: any ConversationService, replies: any ReplySource, voice: AnswerVoice? = nil,
         answerLimit: Duration = ConversationModel.answerLimit, defaults: UserDefaults = .standard) {
        self.service = service
        self.replies = replies
        self.voice = voice
        marin = MarinSetting(defaults: defaults)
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

    private func start(waitingFor phrase: WakePhrase?, repeating answer: Message.ID? = nil) {
        guard !microphone.state.isRunning else { return }
        toRepeat = answer
        notices = []
        run += 1
        beganWithWait = phrase != nil
        isEnding = false
        microphone.start(prepare: { [weak self, replies, run] in
                             try await replies.prepare()
                             self?.endWithoutLink(in: run)
                         },
                         open: { [service] in try await service.start(waitingFor: phrase) },
                         stop: { [service] in _ = await service.stop() },
                         handle: { [weak self] in self?.handle($0) },
                         failed: { [weak self] in self?.failed($0) })
    }

    /// Why: without the link nobody can answer, so neither listening nor a wait for the phrase may go on, also while
    /// nobody speaks.
    /// What: ends run `run` as Stop does, with one message. Until then it looks again at each change.
    private func endWithoutLink(in run: Int) {
        guard run == self.run, microphone.state.isRunning, !isEnding else { return }
        let lost = withObservationTracking { replies.lost } onChange: { [weak self] in
            // The change is not made yet when this is called.
            Task { @MainActor in self?.endWithoutLink(in: run) }
        }
        guard let lost else { return }
        let message: Notice? = if lost == .expired, hasSilentAnswer, let whole {
            // The request for the voice found out, and its own end can come later.
            Self.silent(MarinProblem.sessionEnded.localizedDescription, whole, restarts: true)
        } else if asked != nil {
            // The Mac has a turn. Its failure follows and says what became of it.
            nil
        } else if lost == .locked { Notice(Self.lockedText) } else { Notice(lost) }
        end(message)
    }

    private func end(_ message: Notice?) {
        guard !isEnding, microphone.state.isRunning else { return }
        isEnding = true
        if let message { show(message) }
        holdWaiting()
        Task { await microphone.stop(because: "the connection to the Mac was lost or locked") }
    }

    func stop(because cause: String = "Stop was tapped") async {
        if microphone.state.isRunning {
            // The link is locked too when the app leaves the screen. That is no second reason.
            isEnding = true
            giveUp()
        }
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

    /// The voice gets the answer of `notice` once more. The assistant gets nothing.
    func speakAgain(_ notice: Notice) async {
        guard let again = notices.first(where: { $0.id == notice.id })?.again,
              let index = messages.firstIndex(where: { $0.id == again.answer }) else { return }
        if again.restarts { return start(waitingFor: nil, repeating: again.answer) }
        guard microphone.state == .open, !isReplying, !isAnswering, waiting.isEmpty else { return }
        dismiss(notice)
        messages[index].isPartlySpoken = false
        await speak(messages[index], in: run)
    }

    /// The user went on, or the run is over.
    private func dropAgain(isReplaced: Bool) {
        for index in notices.indices {
            guard let again = notices[index].again else { continue }
            if isReplaced, !again.wasHeard, let answer = messages.firstIndex(where: { $0.id == again.answer }) {
                messages[answer].isReplaced = true
            }
            if isReplaced || !again.restarts { notices[index].again = nil }
        }
    }

    /// Sends one card after the turns that already wait. A reply that is still being spoken makes room.
    func send(_ id: Draft.ID) async {
        guard let index = drafts.firstIndex(where: { $0.id == id }), drafts[index].canSend else { return }
        var card = drafts.remove(at: index)
        card.wasTapped = true
        dropAgain(isReplaced: true)
        waiting.append(card)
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
        if marin.isOn, microphone.state == .open { voice?.warm() }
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
        case .failure(let error): await failed(turn, error, in: run)
        case .success(let reply):
            let isReplaced = waiting.contains { !$0.wasTapped }
            let message = Message(author: .reply, text: reply.text, isReplaced: isReplaced)
            messages.append(message)
            if !isReplaced { await speak(message, in: run) }
        }
    }

    private func failed(_ turn: Draft, _ error: any Error, in run: Int) async {
        let failure = error as? any ReplyFailure
        holdUnanswered(turn, wasSent: failure?.wasSent ?? true, refusal: failure?.refusal)
        if failure?.refusal == nil { notices.append(Notice(error)) }
        guard failure?.endsListening == true else { return }
        holdWaiting()
        guard run == self.run, microphone.state.isRunning else { return }
        isEnding = true
        // In its own task: the stop cancels this one. `isAnswering` stays set until the stop, so no turn is sent.
        await Task { await stop(because: "the connection to the Mac was lost or locked") }.value
    }

    private func speak(_ answer: Message, in run: Int) async {
        guard run == self.run, microphone.state == .open, !isEnding else { return }
        do { whole = try voice?.takes(answer.text, isAllowed: marin.isOn, stillAllowed: { [marin] in await marin.isOn }) == true ? answer.id : nil } catch {
            return show(Notice("\(error.localizedDescription) \(Self.readIt)"))
        }
        // Before the call: `replyEnded` can come before `speak` returns.
        isReplying = true
        failure = nil
        do {
            if whole != nil { try await service.speakWhole(answer.text) } else { try await service.speak(answer.text) }
            // A turn that came during the call could not end the reply yet.
            if isReplying, messages.last?.isReplaced == true { await service.stopReply() }
        } catch {
            if run == self.run { isReplying = false }
            // After a stop in the meantime the reply is on the screen.
            guard error as? ConversationError != .notRunning else { return }
            var message = Notice(error)
            message.again = whole.map { Again(answer: $0) }
            notices.append(message)
        }
    }

    /// The newest message is enough: with a bad connection it would come with each answer.
    private func show(_ message: Notice) {
        notices.removeAll { $0.text == message.text }
        notices.append(message)
    }

    private static let readIt = "Read it on the screen."

    private static func silent(_ reason: String, _ answer: Message.ID, restarts: Bool = false) -> Notice {
        Notice("Marin did not speak this answer. \(reason)", again: Again(answer: answer, restarts: restarts))
    }

    /// Why Marin did not speak answer `id`, or not to its end. Nil when the app closed the request itself.
    private func message(about id: Message.ID, _ reason: SpeechPartFailure.Reason) -> Notice? {
        let stopped = Notice("The voice stopped before the end of this answer.", again: Again(answer: id, wasHeard: true))
        switch reason {
        case .noAudio: return Self.silent(AnswerVoice.NotSpoken().localizedDescription, id)
        case .timedOut: return hasSilentAnswer ? Self.silent(MarinProblem.late.localizedDescription, id) : stopped
        case .failed(let cause):
            if cause == .init(CancellationError()) { return nil }
            if cause == .init(AnswerVoice.PartNotSpoken()) { return stopped }
            // Without a button, because it cannot succeed.
            if cause == .init(MarinProblem.tooLong) { return Notice("\(cause.message) \(Self.readIt)") }
            return Self.silent(cause.message, id, restarts: cause == .init(MarinProblem.sessionEnded))
        }
    }

    /// The voice has the last answer and has not begun it.
    private var hasSilentAnswer: Bool { isReplying && activity == .listening }

    /// An answer is still to come, and nothing of it was heard. `isAnswering` would not do: it can outlast the begin.
    private var awaitsAnswer: Bool { asked != nil || !waiting.isEmpty || hasSilentAnswer }

    private func replaceAnswer() {
        guard let index = messages.lastIndex(where: { $0.author == .reply }) else { return }
        messages[index].isReplaced = true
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
            guard let id = toRepeat, let answer = messages.first(where: { $0.id == id }) else { break }
            toRepeat = nil
            Task { [run] in await speak(answer, in: run) }
        case .text(let words):
            liveText = words
        case .turn(let turn):
            liveText = ""
            var draft = Draft(text: turn.text, mayBeEcho: turn.mayBeEcho, repeatsReply: turn.repeatsReply,
                              isComplete: turn.isComplete)
            if awaitsAnswer, HeldTurn.matches(turn.text) {
                draft.refusal = Draft.saidEarly
                hold(draft)
                return
            }
            // After a stop the package can still deliver a turn.
            guard draft.isCertain, microphone.state == .open, !isEnding else { hold(draft); return }
            dropAgain(isReplaced: true)
            waiting.append(draft)
            // The package ends the reply itself, unless it got it after the turn.
            if hasSilentAnswer {
                replaceAnswer()
                if !isAnswering { Task { await service.stopReply() } }
            }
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
            if let whole {
                self.failure = message(about: whole, failure.reason)
                if self.failure?.again?.wasHeard == true, let index = messages.firstIndex(where: { $0.id == whole }) {
                    messages[index].isPartlySpoken = true
                }
                break
            }
            notices.append(Notice("Not spoken: “\(failure.text)” (\(Self.reason(failure.reason)))"))
        case .replyEnded(let outcome):
            let wasHeard = !hasSilentAnswer
            if activity != .idle { activity = .listening }
            if outcome.end == .replaced { replaceAnswer() }
            let isTold = Self.isTold(outcome)
            if !isTold, let text = Self.message(outcome.end) {
                notices.append(Notice(text, again: whole.map { Again(answer: $0, wasHeard: wasHeard) }))
            }
            // When the conversation is over, `ended` follows, and what waits is not sent.
            guard outcome.end != .conversationEnded else { return }
            isReplying = false
            // After any other end the user went on or stopped the answer. An answer without any sound does not end as finished.
            if outcome.end == .finished || isTold, let failure, !isEnding {
                if failure.again?.restarts == true { end(failure) } else { show(failure) }
            }
            if !isEnding { answerNext() }
        // Only a `PausingConversation` sends it, and this app has none.
        case .paused: break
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
        var message = Notice(error)
        // The answer still waits for the voice.
        message.again = toRepeat.map { Again(answer: $0, restarts: true) }
        notices.append(message)
    }

    /// Turns that wait, and words that never became a turn, stay as cards.
    private func finish() {
        activity = .idle
        isReplying = false
        // A tap would open the microphone, and after a Stop nobody expects that.
        dropAgain(isReplaced: false)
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

    /// Each part that failed has its own message, so the end without any sound adds nothing. After `gaveUp` it does: the rest
    /// was skipped.
    private static func isTold(_ outcome: ReplyOutcome) -> Bool {
        guard case .playbackFailed = outcome.end, case .noSound = outcome.unheard else { return false }
        return outcome.failedParts > 0
    }

    /// Nil for an end that the user caused or expects.
    private static func message(_ end: ReplyOutcome.End) -> String? {
        switch end {
        case .finished, .interruptedByUser, .replaced, .stopped, .conversationEnded: nil
        case .gaveUp: "The reply stopped: too many parts could not be spoken. Any parts after them were skipped."
        case .playbackFailed(let cause): "The reply stopped: \(cause.message)"
        }
    }
}
