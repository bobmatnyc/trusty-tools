import Foundation
import Observation
import TrustyVoiceKit
import VoiceMacCore

/// Why: #14807: the user speaks with the assistant and hears Marin, and always knows what became of each turn.
/// What: one conversation at a time. Start asks the assistant and the gateway first; only then the microphone opens, which it
/// takes at `desk` and gives back at every end. A finished turn is sent after the one before it has ended at the gateway; words said
/// meanwhile are joined to it. Speaking over an answer stops the voice, and the assistant if it still writes. A short "yes", a decline
/// and the app's own voice are shown and not sent. When Marin cannot speak, the answer is written and says so; no other voice speaks.
/// A sleep, a lock and a closed window also end the session, with or without a conversation. It writes no log.
/// Test: `LiveConversationTests`, `ConversationSessionTests`; the sound: by hand on a Mac.
@MainActor @Observable public final class LiveConversation {
    typealias MakeTalk = @MainActor (any SpeechSource, EchoHandling, @escaping @Sendable (String) -> Bool) -> any LiveTalk

    private enum Step { case opening, listening, waiting, speaking, paused, closing }

    /// The turn that the assistant works on.
    private struct Answering {
        let number: Int
        let user: Int
        /// The line of the answer, once it has words.
        var line: Int?
        let task: Task<Void, Never>
    }

    /// Words that wait until the turn before them has ended.
    private struct Pending {
        let line: Int
        var text: String
    }

    /// Nil: no conversation runs.
    private var step: Step?
    private var isOpen = false
    private var level = 0.0
    private var heard = ""
    private var lines = LiveLines()
    private var note: String?
    /// Why the last conversation failed, or could not start.
    private var failure: String?
    private var offersEchoChoice = false
    private var echo = EchoHandling.systemRemoval
    private var canUseTouchID: Bool
    private var dailyLimit: Double?
    /// The session ends as soon as the last conversation has ended at the gateway. Until then nothing uses it.
    private var isLeaving = false

    @ObservationIgnored private let link: any ConversationLink
    @ObservationIgnored private let desk: MicrophoneDesk
    @ObservationIgnored private let makeTalk: MakeTalk
    @ObservationIgnored private var opening: Task<(any AssistantTurn, MarinConversation), any Error>?
    @ObservationIgnored private var talk: (any LiveTalk)?
    @ObservationIgnored private var assistant: (any AssistantTurn)?
    @ObservationIgnored private var ticket: MarinTicket?
    @ObservationIgnored private var answering: Answering?
    @ObservationIgnored private var pending: Pending?
    @ObservationIgnored private var sending: Task<Void, Never>?
    @ObservationIgnored private var voices: [LiveVoice] = []
    /// The line of an answer that is written on without the voice.
    @ObservationIgnored private var muted: Int?
    /// The words that the voice got last, to know them when the microphone hears them.
    @ObservationIgnored private var reading = ""
    /// The turn whose answer was cut last, and its task, which must end before anybody asks what became of the turn.
    @ObservationIgnored private var cutUser: Int?
    @ObservationIgnored private var cutTask: Task<Void, Never>?
    @ObservationIgnored private var replies = 0
    @ObservationIgnored private var locksAtEnd = false
    @ObservationIgnored private var isClosingLate = false
    /// The end of the last conversation at the gateway, after a Stop.
    @ObservationIgnored private var ending: Task<Void, Never>?
    /// How often the session had to end, so that an unlock that has not begun yet does not begin after it.
    @ObservationIgnored private var sessionEnds = 0

    public convenience init(desk: MicrophoneDesk, link: any ConversationLink) {
        let locale = SpeechLanguage.current()
        self.init(desk: desk, link: link) { KitLiveTalk(locale: locale, voice: $0, echo: $1, keepsReply: $2) }
    }

    init(desk: MicrophoneDesk, link: any ConversationLink, makeTalk: @escaping MakeTalk) {
        self.desk = desk
        self.link = link
        self.makeTalk = makeTalk
        // Before the page is shown for the first time.
        canUseTouchID = link.canUseTouchID
        desk.onEnd = { [weak self] in self?.endSession($0) }
    }

    // MARK: What the page shows

    public var isRunning: Bool { step != nil }

    public var state: ConversationState {
        var state = ConversationState(phase: phase)
        state.isMicrophoneOpen = isOpen
        state.level = level
        state.heard = heard
        state.turns = lines.all
        state.notice = notice
        state.dailyLimit = dailyLimit
        state.canUseTouchID = canUseTouchID
        state.offersEchoChoice = offersEchoChoice
        state.canInterrupt = echo != .noInterruption
        switch link.state {
        case .offered(let address): state.pairing = .confirm(address: address)
        case .approving(let characters): state.pairing = .approval(fingerprint: characters)
        case .unpaired, .opening: break
        case .locked, .ready, .revoked: state.isPaired = true
        }
        return state
    }

    private var phase: ConversationState.Phase {
        switch step {
        case .opening: return .opening
        case .listening: return .listening
        case .waiting: return .waiting
        case .speaking: return .speaking
        case .paused: return .pausedByOtherApp
        case .closing: return .closing
        case nil: break
        }
        switch link.state {
        case .unpaired, .offered, .approving: return .needsPairing
        case .opening: return .connecting
        case .locked: return .locked
        case .revoked: return .revoked
        case .ready: return isLeaving ? .locked : failure.map(ConversationState.Phase.error) ?? .off
        }
    }

    private var notice: String? {
        if let note { return note }
        // Without a session the page is another one, and the reason stands beside it.
        if step == nil, link.state != .ready, let failure { return failure }
        return link.state == .revoked ? nil : link.problem?.message
    }

    /// The lid can close at any time, and nothing reports it.
    public func lookForTouchID() {
        let canUse = link.canUseTouchID
        if canUse != canUseTouchID { canUseTouchID = canUse }
    }

    // MARK: Buttons

    public func act(_ action: ConversationAction) {
        lookForTouchID()
        switch action {
        case .start: start(.systemRemoval)
        case .startWithHeadphones: start(.headphones)
        case .startWithoutInterruption: start(.noInterruption)
        case .stop: stop()
        case .useCode(let code): link.read(code: code)
        case .pair:
            guard case .offered(let address) = link.state else { return }
            connect { await $0.pair(with: address) }
        case .unlock: connect { await $0.unlock() }
        case .cancelPairing:
            if case .offered = link.state { link.dropOffer() } else { link.lock() }
        case .removePairing:
            guard step == nil else { return }
            forgetLast()
            link.unpair()
        }
    }

    private func connect(_ work: @escaping @MainActor (any ConversationLink) async -> Void) {
        guard step == nil, !isLeaving else { return }
        failure = nil
        note = nil
        let ends = sessionEnds
        Task { [weak self, link] in
            guard self?.sessionEnds == ends else { return }
            await work(link)
            self?.lookForTouchID()
            await self?.askForUsage()
        }
    }

    private func askForUsage() async {
        guard link.state == .ready, let usage = try? await link.marin.usage() else { return }
        dailyLimit = usage.limit.map { NSDecimalNumber(decimal: $0).doubleValue }
    }

    private func forgetLast() {
        lines.clear()
        heard = ""
        note = nil
        failure = nil
        offersEchoChoice = false
        cutUser = nil
    }

    // MARK: Start and end

    private func start(_ echo: EchoHandling) {
        guard step == nil, link.state == .ready, !isLeaving else { return }
        guard desk.take(.conversation, end: { [weak self] in self?.end($0) }) else {
            note = "The microphone is in use. Wait until the \(desk.holder == .meeting ? "meeting" : "dictation") has ended."
            return
        }
        forgetLast()
        self.echo = echo
        reading = ""
        muted = nil
        locksAtEnd = false
        isClosingLate = false
        step = .opening
        // Only this task can be cancelled: the microphone's own end must always be waited for.
        opening = Task { [link] in
            let assistant = try await link.openConversation()
            return (assistant, try await link.marin.start())
        }
        Task {
            await run(echo)
            await close()
        }
    }

    private func run(_ echo: EchoHandling) async {
        do {
            guard let opening else { return }
            let (assistant, marin) = try await opening.value
            let ticket = MarinTicket(marin)
            self.assistant = assistant
            self.ticket = ticket
            guard step != .closing else { return }
            let talk = makeTalk(link.voice(in: ticket), echo, link.heldWords.matches)
            self.talk = talk
            let sounds = talk.sounds()
            let meter = Task { [weak self] in
                for await sound in sounds { self?.measure(sound) }
            }
            defer { meter.cancel() }
            let events = try await talk.start()
            // A stop that came before the start found nothing to end.
            if step == .closing { await talk.stop() }
            for await event in events { take(event) }
        } catch {
            if step != .closing, !(error is CancellationError) { failure = error.localizedDescription }
        }
    }

    private func measure(_ sound: VoiceSound) {
        let new = sound.speaker == .user && isOpen ? ConversationState.level(of: sound.samples) : 0
        if new != level { level = new }
    }

    private func stop() {
        guard let step else { return }
        if step != .closing {
            self.step = .closing
            heard = ""
            cutAnswer(because: Self.endedFirst)
            dropPending()
            opening?.cancel()
        }
        // Also again: the microphone may still be open.
        if let talk { Task { await talk.stop() } }
    }

    /// The desk asks for the end.
    private func end(_ why: TesterEnd) {
        guard step != nil else { return }
        if why != .shortcut { locksAtEnd = true }
        guard step != .closing else { return }
        stop()
        note = why.sentence
    }

    /// Why: #14807: after a lock nobody may speak with the assistant without Touch ID, also when no conversation ran.
    /// What: ends an open session, and a pairing or a connection that is under way. A running conversation does it by itself,
    /// in `close`. An end at the gateway that is under way goes first, because the lock would close its request.
    /// Test: `ConversationSessionTests`
    private func endSession(_ why: TesterEnd) {
        guard why == .asleep || why == .fullClosed else { return }
        sessionEnds += 1
        guard step == nil, !isLeaving else { return }
        switch link.state {
        case .unpaired, .offered, .locked, .revoked: break
        case .opening, .approving: link.lock()
        case .ready:
            isLeaving = true
            Task {
                await ending?.value
                // `leave` locks at once, and then only waits for a cancel.
                isLeaving = false
                await link.leave()
            }
        }
    }

    /// The desk stays taken until the microphone is closed, so the red point stays too.
    private func close() async {
        step = .closing
        cutAnswer(because: Self.endedFirst)
        dropPending()
        voices.forEach { $0.writer.finish() }
        voices = []
        if isClosingLate {
            let why = note
            note = "The microphone is still closing. If this stays, quit Trusty Voice."
            await talk?.waitUntilClosed()
            note = why
        }
        isOpen = false
        level = 0
        heard = ""
        talk = nil
        opening = nil
        desk.giveBack(.conversation)
        let assistant = assistant, ticket = ticket, user = cutUser, cut = cutTask
        self.assistant = nil
        self.ticket = nil
        if locksAtEnd {
            // The lock would close the request for the end, so that goes first.
            if let ticket { await link.marin.end(id: ticket.id) }
            await link.leave()
            step = nil
        } else {
            step = nil
            if let ticket {
                let ending = Task { [link] in _ = await link.marin.end(id: ticket.id) }
                self.ending = ending
                await ending.value
            }
        }
        await cut?.value
        await assistant?.waitUntilIdle()
        if assistant?.takeUnsent() != nil, let user { lines.mark(.notSent(reason: Self.endedFirst), of: user) }
        await askForUsage()
    }

    /// For the end of the app: returns when the conversation is over at the gateway too, or after `limit`.
    public func waitUntilFinished(_ limit: Duration = .seconds(4)) async {
        let end = ContinuousClock.now + limit
        while step != nil, ContinuousClock.now < end { try? await Task.sleep(for: .milliseconds(20)) }
    }

    private static let endedFirst = "The conversation ended first."

    // MARK: Events

    private func take(_ event: ConversationEvent) {
        switch event {
        case .microphone(let isOpen):
            self.isOpen = isOpen
            if !isOpen { level = 0 }
        case .waiting: break
        case .listening: show(isBusy ? .waiting : .listening)
        case .text(let words):
            guard step != .closing else { break }
            heard = words
            if !words.isEmpty { note = nil }
        case .turn(let turn):
            heard = ""
            take(turn)
        case .speaking, .replyResumed:
            voices.first?.hasBegun = true
            show(.speaking)
        case .replyPaused: show(.listening)
        case .replyPartFailed(let failure): voices.first?.reason = failure.reason.sentence
        case .replyEnded(let outcome): voiceEnded(outcome)
        case .recognitionFailed: note = "Some words were not recognized."
        case .paused:
            // The kit hands out no turn for them.
            if !heard.isEmpty { note = "Another app started recording, so your last words were not sent. Say them again when it is done." }
            heard = ""
            level = 0
            show(.paused)
        case .ended(let outcome):
            isClosingLate = outcome.releaseError != nil
            guard step != .closing, let error = outcome.error else { break }
            offersEchoChoice = echo == .systemRemoval && error.canMeanNoEchoRemoval
            failure = offersEchoChoice ? ConversationTexts.echoChoice : error.sentence
        }
    }

    /// While it closes, the step stays.
    private func show(_ next: Step) { if let step, step != .closing { self.step = next } }

    /// After a change that is no event of the microphone. Only an event ends a pause.
    private func settle() {
        guard step != .paused, step != .opening, voices.first?.hasBegun != true else { return }
        show(isBusy ? .waiting : .listening)
    }

    private var isBusy: Bool { answering != nil || pending != nil || !voices.isEmpty }

    // MARK: Turns

    private func take(_ turn: VoiceTurn) {
        let text = turn.text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.contains(where: { $0.isLetter || $0.isNumber }) else { return }
        if step == .closing { lines.add(.user, text, .notSent(reason: Self.endedFirst)); return }
        guard turn.isComplete else {
            lines.add(.user, text, .notSent(reason: "Some words may be missing. Say it again."))
            return
        }
        if OwnVoice.isLikely(turn, reading: reading) { lines.add(.user, text, .ownVoice); return }
        // Never joined, and no reply to an answer that is still awaited.
        if link.heldWords.matches(text) {
            lines.add(.user, text, .notSent(reason: link.heldWords.problem.message))
            return
        }
        if let waiting = pending {
            join(waiting.text + " " + text, to: waiting.line)
            return
        }
        cutUser = nil
        cutAnswer(because: "You went on before it was whole.")
        pending = Pending(line: lines.add(.user, text), text: text)
        settle()
        sending = Task { [weak self] in await self?.sendPending() }
    }

    private func join(_ text: String, to line: Int) {
        pending?.text = text
        lines.write(text, to: line)
    }

    /// The gateway runs one turn after the other, and only one may be under way for the answer to be the right one.
    private func sendPending() async {
        guard let assistant else { return }
        if !voices.isEmpty { await talk?.stopReply() }
        await cutTask?.value
        await assistant.waitUntilIdle()
        guard !Task.isCancelled else { return }
        // The assistant does not have the turn before, so its words belong to this one.
        if let unsent = assistant.takeUnsent(), let earlier = cutUser, let waiting = pending {
            lines.remove(earlier)
            join(unsent + " " + waiting.text, to: waiting.line)
        }
        // If the gateway refuses another one, the next request for speech gets the reason.
        if let ticket, ticket.isIdle(), let next = try? await link.marin.start() { ticket.renew(next) }
        guard !Task.isCancelled, step != .closing, let turn = pending else { return }
        pending = nil
        sending = nil
        cutUser = nil
        answer(turn, by: assistant)
    }

    private func dropPending() {
        sending?.cancel()
        sending = nil
        if let pending { lines.mark(.notSent(reason: Self.endedFirst), of: pending.line) }
        pending = nil
    }

    private func answer(_ turn: Pending, by assistant: any AssistantTurn) {
        replies += 1
        let number = replies
        let task = Task { [weak self] in
            var sentences = SpokenText(), whole = ""
            do {
                for try await grown in assistant.reply(to: turn.text) {
                    guard let self, self.answering?.number == number else { return }
                    whole = grown
                    self.write(grown)
                    await self.say(sentences.take(grown, isFinal: false), in: number)
                }
                guard let self, self.answering?.number == number else { return }
                await self.say(sentences.take(whole, isFinal: true), in: number)
                self.written(number)
            } catch {
                self?.failed(error, in: number)
            }
        }
        answering = Answering(number: number, user: turn.line, task: task)
        settle()
        // A failure means nothing.
        Task { [link] in await link.warmVoice() }
    }

    private func write(_ markdown: String) {
        let text = PlainAnswer.of(markdown)
        guard !text.isEmpty else { return }
        if let line = answering?.line { lines.write(text, to: line) } else { answering?.line = lines.add(.assistant, text) }
    }

    private func written(_ number: Int) {
        guard let done = answering, done.number == number else { return }
        answering = nil
        if done.line == nil { lines.mark(.noAnswer(reason: "The answer was empty."), of: done.user) }
        finishWriting(done.line)
        settle()
    }

    private func failed(_ error: any Error, in number: Int) {
        guard let done = answering, done.number == number else { return }
        answering = nil
        finishWriting(done.line)
        let problem = error as? LinkProblem ?? LinkProblem(error.localizedDescription, turn: .sent, endsListening: false)
        let mark: ConversationState.Turn.Mark = switch problem.turn {
        case .notSent: .notSent(reason: problem.message)
        case .notConfirmed: .notConfirmed
        case .sent: .noAnswer(reason: problem.message)
        }
        lines.mark(mark, of: done.user)
        if problem.endsListening {
            failure = problem.message
            stop()
        } else {
            settle()
        }
    }

    /// Ends the turn at the assistant too. What it wrote stays.
    private func cutAnswer(because reason: String) {
        guard let cut = answering else { return }
        answering = nil
        cut.task.cancel()
        cutUser = cut.user
        cutTask = cut.task
        if let line = cut.line { lines.mark(.stopped, of: line) } else { lines.mark(.noAnswer(reason: reason), of: cut.user) }
        muted = cut.line
        finishWriting(cut.line)
    }

    // MARK: Marin

    /// Hands whole sentences to the voice. The first one opens it.
    private func say(_ sentences: [String], in number: Int) async {
        let parts = sentences.map(PlainAnswer.of).filter { $0.contains { $0.isLetter || $0.isNumber } }
        guard !parts.isEmpty, let line = answering?.line, muted != line, step != .closing, let talk else { return }
        if step == .paused { return doNotSpeak(line, because: "Another app is recording.") }
        if !voices.contains(where: { $0.line == line }) {
            let (stream, writer) = AsyncStream.makeStream(of: String.self)
            let voice = LiveVoice(line: line, writer: writer)
            // Before the call: the end can come before it returns.
            voices.append(voice)
            reading = ""
            do { try await talk.speak(stream) } catch {
                voices.removeAll { $0 === voice }
                if answering?.number == number { doNotSpeak(line, because: error.localizedDescription) }
                return
            }
            guard answering?.number == number else {
                // The user went on during the call.
                writer.finish()
                await talk.stopReply()
                return
            }
        }
        guard let voice = voices.first(where: { $0.line == line }) else { return }
        for part in parts {
            voice.writer.yield(part)
            reading += " " + part
        }
    }

    private func doNotSpeak(_ line: Int, because reason: String) {
        muted = line
        lines.mark(.marinUnavailable(reason: reason), of: line)
    }

    private func finishWriting(_ line: Int?) { voices.first { $0.line == line }?.writer.finish() }

    private func voiceEnded(_ outcome: ReplyOutcome) {
        guard !voices.isEmpty else { return }
        let voice = voices.removeFirst()
        voice.writer.finish()
        // What the assistant still writes is not spoken.
        muted = voice.line
        switch outcome.end {
        case .finished: if outcome.failedParts > 0 { notHeard(voice, voice.reason) }
        case .interruptedByUser, .replaced:
            if answering?.line == voice.line { cutAnswer(because: "") } else { lines.markUnlessSet(.notSpokenToEnd, of: voice.line) }
        case .stopped, .conversationEnded: lines.markUnlessSet(.notSpokenToEnd, of: voice.line)
        case .gaveUp: notHeard(voice, voice.reason ?? outcome.unheard?.localizedDescription)
        case .playbackFailed(let cause):
            let reason = outcome.unheard?.localizedDescription ?? cause.message
            // The gateway sent no sound for a short answer, and it said why. The speaker is not the cause.
            if case .noSound? = outcome.unheard { notHeard(voice, voice.reason ?? reason) } else { notHeard(voice, reason) }
        }
        settle()
        // The gateway no longer accepts the session, so no turn can be sent either.
        if link.state != .ready, step != .closing {
            failure = link.problem?.message ?? SpokenTurnRefusal.sessionEnded.localizedDescription
            stop()
        }
    }

    private func notHeard(_ voice: LiveVoice, _ reason: String?) {
        let reason = reason ?? "Marin made no sound."
        if voice.hasBegun { note = reason }
        lines.markUnlessSet(voice.hasBegun ? .notSpokenToEnd : .marinUnavailable(reason: reason), of: voice.line)
    }
}
