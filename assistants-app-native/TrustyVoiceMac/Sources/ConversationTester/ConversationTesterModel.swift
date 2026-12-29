import Foundation
import Observation
import TrustyVoiceKit
import VoiceMacCore

/// One text of the user, as it was heard or typed.
struct ConversationLine: Identifiable, Equatable {
    let id: Int
    let text: String
    let isTyped: Bool
    /// The microphone probably heard the app, so it is not read back.
    var isOwnVoice = false
}

/// Why: the user tries how it feels to speak with the Mac. It answers with the same words only, so no model is needed.
/// What: one conversation at a time. Each turn, which a pause ends, and each typed text is read back in order. It takes the
/// microphone at `desk` before it opens it, and gives it back after it is closed; every end that the desk asks for ends it,
/// also the dictation shortcut. The texts are in memory only, until the next start or the end of the app.
/// Test: `ConversationTesterModelTests`; the sound: by hand on a Mac.
@MainActor @Observable public final class ConversationTesterModel {
    enum Phase: Equatable {
        case idle, starting, listening, reading, stopping
        var name: String {
            switch self {
            case .idle: "Off"
            case .starting: "Opening the microphone…"
            case .listening: "Listening…"
            case .reading: "Reading back…"
            case .stopping: "Closing the microphone…"
            }
        }
    }

    private(set) var phase = Phase.idle
    /// The words of the turn that is not over yet.
    private(set) var heard = ""
    private(set) var lines: [ConversationLine] = []
    /// One plain sentence, or nil.
    private(set) var note: String?
    /// Echo removal did not start. The user decides how to go on.
    private(set) var needsEchoChoice = false
    /// From the order to read until the end of the reading, also while it waits or is paused.
    private(set) var isReading = false
    private(set) var voice: AppleVoice?
    private(set) var hasLookedForVoice = false
    private(set) var copiedID: Int?
    private(set) var echo = EchoHandling.systemRemoval
    /// "Right", "hmm" and the like, in the sound only.
    var hasSounds = true

    @ObservationIgnored let desk: MicrophoneDesk
    @ObservationIgnored let locale: Locale
    @ObservationIgnored private let copyText: @MainActor (String, @escaping @MainActor () -> Void) -> Void
    @ObservationIgnored private let makeTalk: @MainActor (Locale, EchoHandling) -> any Talk
    @ObservationIgnored private var plan: ReadingPlan
    @ObservationIgnored private var talk: (any Talk)?
    @ObservationIgnored private var waiting: [String] = []
    /// What the voice says now, or said last, with the small sounds.
    @ObservationIgnored private var reading = ""
    /// The calls to `talk` run in the order of the clicks.
    @ObservationIgnored private var calls: Task<Void, Never>?
    @ObservationIgnored private var nextID = 0
    /// The conversation is over, but its microphone was not closed in time.
    @ObservationIgnored private var isClosingLate = false

    /// `copy` puts a text on the clipboard and then calls its second argument.
    public convenience init(desk: MicrophoneDesk, copy: @escaping @MainActor (String, @escaping @MainActor () -> Void) -> Void) {
        let locale = SpeechLanguage.current()
        self.init(desk: desk, locale: locale, plan: ReadingPlan(isEnglish: locale.language.languageCode == .english), copy: copy) {
            KitTalk(locale: $0, echo: $1)
        }
    }

    init(desk: MicrophoneDesk, locale: Locale, plan: ReadingPlan,
         copy: @escaping @MainActor (String, @escaping @MainActor () -> Void) -> Void,
         makeTalk: @escaping @MainActor (Locale, EchoHandling) -> any Talk) {
        self.desk = desk
        self.locale = locale
        self.plan = plan
        copyText = copy
        self.makeTalk = makeTalk
    }

    var isRunning: Bool { phase != .idle }
    /// While it stops, nothing more is read.
    var canSend: Bool { phase == .listening || phase == .reading }
    var hasSoundsForLanguage: Bool { plan.isEnglish }

    // MARK: Buttons

    /// `echo` is another one than `.systemRemoval` only after the user chose it, and only for this conversation.
    func start(_ echo: EchoHandling = .systemRemoval) {
        guard phase == .idle else { return }
        guard desk.take(.conversation, end: { [weak self] in self?.end($0) }) else {
            note = "The microphone is in use. Wait until the \(desk.holder == .meeting ? "meeting" : "dictation") has ended."
            return
        }
        phase = .starting
        self.echo = echo
        lines = []
        waiting = []
        heard = ""
        reading = ""
        note = nil
        copiedID = nil
        needsEchoChoice = false
        let talk = makeTalk(locale, echo)
        self.talk = talk
        calls = nil
        Task { [weak self] in
            do {
                let events = try await talk.start()
                // A stop that came before the start found nothing to end.
                if self?.phase == .stopping { await talk.stop() }
                for await event in events { self?.take(event) }
            } catch {
                self?.take(.ended(ConversationOutcome(error: error as? ConversationError ?? .notRunning)))
            }
            await self?.close(talk)
        }
    }

    func stop() {
        guard let talk, phase != .stopping else { return }
        phase = .stopping
        waiting = []
        // Not behind the calls that wait: Stop ends the voice at once.
        Task { await talk.stop() }
    }

    /// Ends the reading only. What waits is dropped too, as when the user speaks.
    func interrupt() {
        waiting = []
        guard isReading, let talk else { return }
        inOrder { await talk.stopReading() }
    }

    /// A typed text goes before everything that is being read.
    func send(_ text: String) -> Bool {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard canSend, !text.isEmpty else { return false }
        interrupt()
        add(text, isTyped: true)
        readBack(text)
        return true
    }

    func copy(_ line: ConversationLine) { copyText(line.text) { [weak self] in self?.copiedID = line.id } }

    /// The list of voices can take a moment, so it is not read on the main thread.
    func lookForVoice() async {
        voice = await Task.detached { [locale] in AppleVoice.inUse(for: locale) }.value
        hasLookedForVoice = true
    }

    // MARK: Events

    private func end(_ why: TesterEnd) {
        guard isRunning, phase != .stopping else { return }
        stop()
        note = switch why {
        case .shortcut: "The dictation shortcut ended the conversation. Press it again to dictate."
        case .fullClosed, .fullAway: "The conversation ended because this window was closed or out of sight."
        case .asleep: "The conversation ended because the Mac slept or was locked."
        case .quit: nil
        }
    }

    private func take(_ event: ConversationEvent) {
        switch event {
        case .microphone, .waiting: break
        case .listening, .replyPaused: show(.listening)
        case .speaking, .replyResumed: show(.reading)
        case .text(let text): heard = text
        case .turn(let turn): take(turn)
        case .replyPartFailed(let failure):
            if ReadingPlan.isSound(failure.text) { break }
            note = hasLookedForVoice && voice == nil ? "A part was not read aloud. This Mac may have no Apple voice for the language." : "A part was not read aloud."
        case .replyEnded(let outcome): readingEnded(outcome.end)
        case .recognitionFailed: note = "Some words were not recognized."
        case .ended(let outcome):
            isReading = false
            waiting = []
            if let error = outcome.error { explain(error) }
            isClosingLate = outcome.releaseError != nil
        }
    }

    /// While it stops, the phase stays.
    private func show(_ next: Phase) { if isRunning, phase != .stopping { phase = next } }

    private func take(_ turn: VoiceTurn) {
        heard = ""
        let isOwn = OwnVoice.isLikely(turn, reading: reading)
        add(turn.text, isTyped: false, isOwnVoice: isOwn)
        if !isOwn, canSend { readBack(turn.text) }
    }

    private func add(_ text: String, isTyped: Bool, isOwnVoice: Bool = false) {
        lines.append(ConversationLine(id: nextID, text: text, isTyped: isTyped, isOwnVoice: isOwnVoice))
        nextID += 1
    }

    private func readingEnded(_ end: ReplyOutcome.End) {
        isReading = false
        switch end {
        case .interruptedByUser, .conversationEnded: waiting = []
        case .gaveUp, .playbackFailed:
            waiting = []
            note = "The text was not read to its end."
        case .finished, .stopped, .replaced: break
        }
        readNext()
    }

    // MARK: Reading

    private func readBack(_ text: String) {
        waiting.append(text)
        readNext()
    }

    private func readNext() {
        guard canSend, !isReading, !waiting.isEmpty, let talk else { return }
        let pieces = plan.pieces(of: waiting.removeFirst(), withSounds: hasSounds)
        reading = pieces.map(\.text).joined(separator: " ")
        isReading = true
        inOrder { [weak self] in
            // It fails only when the conversation has ended; `.ended` tells why.
            do { try await talk.read(pieces) } catch { self?.isReading = false }
        }
    }

    private func inOrder(_ call: @escaping @MainActor () async -> Void) {
        let before = calls
        calls = Task {
            await before?.value
            await call()
        }
    }

    // MARK: End

    /// The desk stays taken until the microphone is closed, so the red point stays too.
    private func close(_ talk: any Talk) async {
        isReading = false
        heard = ""
        if isClosingLate {
            let why = note
            phase = .stopping
            note = "The microphone is still closing. If this stays, quit Trusty Voice."
            await talk.waitUntilClosed()
            note = why
            isClosingLate = false
        }
        phase = .idle
        self.talk = nil
        calls = nil
        desk.giveBack(.conversation)
    }

    private func explain(_ error: ConversationError) {
        // A Mac whose microphone and speaker do not fit together can also stay silent in place of an error.
        if echo == .systemRemoval {
            switch error {
            case .voiceProcessingUnavailable, .listening(.noAudio), .listening(.microphoneDidNotStart):
                needsEchoChoice = true
                note = "The echo removal of macOS did not start, so the app could hear itself."
                return
            default: break
            }
        }
        note = switch error {
        case .listening(.microphonePermissionDenied): "Trusty Voice may not use the microphone. Allow it in System Settings, Privacy & Security."
        case .listening(.speechPermissionDenied): "Trusty Voice may not use speech recognition. Allow it in System Settings, Privacy & Security."
        case .listening(.onDeviceRecognitionUnavailable), .listening(.recognizerUnavailable):
            "This Mac cannot recognize the language by itself now. Switch on Dictation in System Settings, Keyboard, and try again."
        default: "The conversation ended. \(error.localizedDescription)"
        }
    }
}
