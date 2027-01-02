import Foundation
import LocalSpeech
import Observation

public enum Notice: Equatable, Sendable {
    case microphoneMissing, microphoneReady, microphoneFailed
    case languageUnsupported, modelReady
    /// The chosen engine cannot use sound yet; the pane says why under the notice.
    case notReady
    case recognitionFailed, nothingHeard
    /// The user quit while a kept text went in.
    case quitWaited
}

public enum Phase: Equatable, Sendable {
    /// `preparing`: the engine loads its model and the microphone is off.
    case idle, starting, preparing, recording, transcribing, inserting
    case notice(Notice)
    /// Text that did not go into a field. It stays until the user inserts or discards it, or dictates again.
    case held(String, Reason)
}

/// Why: the shortcut, the pane and the menu all act on one dictation.
/// What: the state of the app. Work on the microphone and the transcriber runs in `work`, one piece
/// after the other; a cancel does not wait for the piece it ends. `run` changes with each start and cancel; a piece of an older run changes nothing.
/// Test: `DictationControllerTests`, `ShortcutEditingTests`
@MainActor @Observable public final class DictationController {
    public internal(set) var phase = Phase.idle {
        didSet {
            syncHotKeys()
            dropLinesWithoutWork()
        }
    }
    /// The turning lines while the app writes and pastes, and just after it; see DictationController+Paste.swift.
    public internal(set) var pasteRoll: PasteRoll?
    /// The picture of the sound for `ScopeTrace` and `ScopeWave`.
    public let scope = ScopeModel()
    /// How clear the glass of Mini is; see DictationController+Look.swift.
    public internal(set) var clearness: Double
    /// The user's own words.
    public let words: VocabularyModel
    /// Set when a new recording was refused because of held text.
    public internal(set) var isBlockedByHeldText = false
    /// Counts the times that the notice of a kept text has to catch the eye: when it comes, and at each refused start or quit.
    public private(set) var heldSignals = 0
    /// A password field was or is there, so no window shows the text. It stays so until a new recording.
    public internal(set) var isHeldTextHidden = false
    /// What the last click on Copy did for the text that is kept now. Nil before the first one.
    public internal(set) var heldCopy: HeldCopy?

    /// Why no field was found, while text is held for that reason.
    public internal(set) var missingField: MissingField?

    // Past dictations; see DictationController+History.swift.
    public internal(set) var history = History()
    public internal(set) var isHistoryOpen = false
    /// The entry that was copied last, so that its button can say so.
    public internal(set) var copiedID: Int?

    /// The newer build of the last look, and the notice about one; see UpdateNotice.swift.
    public internal(set) var readyBuild: ReadyBuild?
    public internal(set) var updateNotice: ReadyBuild?
    /// Checks again and says where the build is.
    @ObservationIgnored public var openUpdateDetails: @MainActor () -> Void = {}

    // The cue of the folded Mini; see DictationController+Ready.swift.
    var placeAcceptsText = false
    var isKeyboardProtected = false
    @ObservationIgnored var cueWork: Task<Void, Never>?
    /// The app that tells about its focus now.
    @ObservationIgnored var watchedApp: Int32?
    /// The apps that were asked for the cue to show their fields.
    @ObservationIgnored var askedApps: Set<Int32> = []

    // The speech engine; see DictationController+Engine.swift.
    public internal(set) var engine: EngineID
    /// Nil until the app has looked.
    public internal(set) var model: SpeechModel?
    public internal(set) var isPreparing = false
    public internal(set) var download: ModelDownload?
    public internal(set) var engineProblem: EngineProblem?

    // The shortcut editor; see DictationController+Shortcut.swift.
    public internal(set) var shortcut: Shortcut
    public internal(set) var draft: Shortcut? { didSet { syncHotKeys() } }
    public internal(set) var draftProblem: String?
    public internal(set) var isShortcutRefused = false
    public internal(set) var showsClashNote: Bool
    public internal(set) var isPaneOpen = false
    public private(set) var isAccessibilityMissing: Bool

    // Mini and Full; see DictationController+Views.swift.
    public internal(set) var viewMode: ViewMode
    public internal(set) var section: FullSection
    public internal(set) var isViewOpen = true
    /// Full is open, but in the Dock, hidden or on another Space.
    public internal(set) var isFullAway = false
    /// Other windows cover all of Full.
    public internal(set) var isFullCovered = false
    public internal(set) var fullHasKeyboard = false
    /// The file panel is open. What it chooses is shown in Full.
    public var isChoosingFile = false
    /// The testers of the Beta section take the microphone here.
    public let desk = MicrophoneDesk()
    /// Counts the wishes to have Full in front.
    public internal(set) var fullRequests = 0
    /// The start of the recording that runs or was the last one.
    public private(set) var recordingStart = Date.distantPast

    @ObservationIgnored let ports: Ports
    @ObservationIgnored let insertion: TextInsertion
    @ObservationIgnored var registered: Shortcut?
    @ObservationIgnored var isEscapeRegistered = false
    @ObservationIgnored var engineWork: Task<Void, Never>?
    @ObservationIgnored var downloadWork: Task<Void, Never>?
    @ObservationIgnored var downloadRun = 0
    @ObservationIgnored private var run = 0
    @ObservationIgnored var pasteEnd: Task<Void, Never>?
    @ObservationIgnored var isInsertingHeldText = false
    /// The user wanted to quit meanwhile.
    @ObservationIgnored var isQuitAsked = false
    /// The entry of the kept text in the list. Nil when it was not put there.
    var heldID: Int?
    /// A quit was refused because of an earlier text in the list.
    var isQuitRefused = false
    /// The sound, the recognition or the user's session ended by itself, so the text is not inserted.
    @ObservationIgnored private var brokeEarly = false
    /// A password field had the focus at the start, the stop or the insertion, or may have had it at the stop, so the text is
    /// not kept.
    @ObservationIgnored private var isPrivate = false
    @ObservationIgnored private var target: Task<Field?, Never>?
    /// `inputCount` at the start and, once it came, right after the stop.
    @ObservationIgnored private var inputs: (start: Int, stop: Int?) = (0, nil)
    @ObservationIgnored private var work: Task<Void, Never>?
    /// The question that is on the screen now. Meanwhile no key, button or menu line of the app changes the work, so that
    /// "Keep" keeps all of it; only a lock or the sleep of the Mac still ends it.
    public var shownQuitQuestion: QuitQuestion? { didSet { syncHotKeys() } }
    /// How many calls to close the microphone are under way.
    @ObservationIgnored private var closings = 0
    var isMicrophoneClosing: Bool { closings > 0 }

    /// The system parts, real or fake.
    public struct Ports {
        let hotKeys: any HotKeys
        let permissions: any Permissions
        let focus: any FocusReader
        let clipboard: any Clipboard
        let pasteKey: any PasteKey
        let microphone: any Microphone
        /// The same object each time for the same engine.
        let transcriber: @MainActor (EngineID) -> any Transcriber
        let store: any SettingsStore
        let vocabulary: any VocabularyStore
        let log: any EventLog
        let pause: @MainActor (Duration) async -> Void
        /// The clock of the insertion.
        let now: @MainActor () -> ContinuousClock.Instant

        public init(hotKeys: any HotKeys, permissions: any Permissions, focus: any FocusReader,
                    clipboard: any Clipboard, pasteKey: any PasteKey, microphone: any Microphone,
                    transcriber: @escaping @MainActor (EngineID) -> any Transcriber, store: any SettingsStore,
                    vocabulary: any VocabularyStore, log: any EventLog,
                    pause: @escaping @MainActor (Duration) async -> Void,
                    now: @escaping @MainActor () -> ContinuousClock.Instant = { .now }) {
            self.hotKeys = hotKeys
            self.permissions = permissions
            self.focus = focus
            self.clipboard = clipboard
            self.pasteKey = pasteKey
            self.microphone = microphone
            self.transcriber = transcriber
            self.store = store
            self.vocabulary = vocabulary
            self.log = log
            self.pause = pause
            self.now = now
        }
    }

    public init(_ ports: Ports) {
        self.ports = ports
        words = VocabularyModel(ports.vocabulary)
        insertion = TextInsertion(focus: ports.focus, clipboard: ports.clipboard, pasteKey: ports.pasteKey,
                                  permissions: ports.permissions, pause: ports.pause, now: ports.now)
        shortcut = ports.store.shortcut
        engine = ports.store.engine
        viewMode = ports.store.viewMode
        section = ports.store.section
        clearness = FaceGlass.allowed(ports.store.clearness)
        showsClashNote = !ports.store.clashNoteAnswered && ports.store.shortcut == .optionW
        isAccessibilityMissing = !ports.permissions.accessibility
        isPaneOpen = showsClashNote
        syncHotKeys()
        insertion.pressed = { [weak self] in self?.beginPaste() }
        desk.isDictating = { [weak self] in self?.isDictating == true }
        refreshEngine()
        // The engine that is not chosen may have left something too.
        for engine in EngineID.allCases {
            Task { await ports.transcriber(engine).removeLeftovers() }
        }
    }

    public var isPaneVisible: Bool {
        phase != .idle || draft != nil || isPaneOpen || isHistoryOpen
    }

    /// macOS does not tell when the user switches Accessibility on, so the app looks from time to time.
    public func refreshPermissions() {
        let isMissing = !ports.permissions.accessibility
        if isMissing != isAccessibilityMissing { isAccessibilityMissing = isMissing }
        refreshKeyboardProtection()
    }

    /// The Mac goes to sleep, or its screen is locked. The microphone must not stay open or open again
    /// later, and text must not go anywhere without the user. What they said so far is kept.
    public func interrupt() {
        desk.askToEnd(.asleep)
        switch phase {
        case .starting, .preparing: throwAway()
        case .recording: stop(early: true, isLocked: true)
        case .transcribing: brokeEarly = true
        case .inserting: insertion.stop()
        case .idle, .notice, .held: break
        }
    }

    /// The buttons and the menu, and the shortcut but for a kept text; see `pressShortcut`.
    public func toggle() {
        guard !ignoresForQuestion() else { return }
        guard draft == nil else { return }
        guard desk.holder == nil else { return desk.askToEnd(.shortcut) }
        switch phase {
        case .idle, .notice: start()
        case .recording: stop(early: false)
        case .held:
            if isHeldTextCopied { return start() }
            refuseForHeldText()
            ports.log.note(.ignoredPress(.textKept))
        case .starting: ports.log.note(.ignoredPress(.starting))
        case .preparing: ports.log.note(.ignoredPress(.preparing))
        case .transcribing: ports.log.note(.ignoredPress(.writing))
        case .inserting: ports.log.note(.ignoredPress(.inserting))
        }
    }

    /// Esc and the Cancel button: the sound and the text are thrown away.
    public func cancel() {
        if shownQuitQuestion == nil { throwAway() }
    }

    /// For the shortcut and the buttons.
    func ignoresForQuestion() -> Bool {
        guard shownQuitQuestion != nil else { return false }
        ports.log.note(.ignoredPress(.quitQuestion))
        return true
    }

    private func throwAway() {
        switch phase {
        case .starting, .preparing, .recording, .transcribing: break
        case .idle, .inserting, .notice, .held: return
        }
        run += 1
        target?.cancel()
        scope.clear()
        phase = .idle
        ports.log.note(.cancelled)
        // Not after the running piece, which may hang. Pieces of the old run look at `run` after each wait.
        // Both take their own session here, before a newer one can exist.
        let closing = closeMicrophone(), ending = transcriber.cancel()
        work = Task {
            await closing.value
            await ending.value
        }
    }

    /// The phase can change before the microphone is closed. Until then no tester gets it.
    private func closeMicrophone() -> Task<Void, Never> {
        closings += 1
        let closing = ports.microphone.stop()
        return Task {
            await closing.value
            closings -= 1
        }
    }

    /// Discard for held text, Close for a notice or an open pane. The list closes only with the pane.
    public func dismiss() {
        isPaneOpen = false
        isBlockedByHeldText = false
        switch phase {
        case .held, .notice: phase = .idle
        case .idle: isHistoryOpen = false
        default: break
        }
    }

    /// The one check of every way to quit. False while text waits that the user has not copied or discarded, and in the middle of
    /// a recording until the user has said yes to `quitQuestion`. `confirmed` is the question that got the yes; it counts for
    /// no other. A second quit while a question is there answers nothing.
    public func prepareToQuit(confirmed: QuitQuestion? = nil) -> Bool {
        guard shownQuitQuestion == nil else { return false }
        if case .held = phase, !isHeldTextCopied {
            refuseForHeldText()
            return false
        }
        // The text would be lost with the app. Before the key press it is kept again, and after it, it goes in.
        if isInsertingHeldText {
            insertion.stop()
            isQuitAsked = true
            return false
        }
        if refusesQuitForEarlierText() { return false }
        if let quitQuestion, quitQuestion != confirmed { return false }
        desk.askToEnd(.quit)
        throwAway()
        downloadWork?.cancel()
        insertion.stop()
        insertion.restoreClipboard()
        return true
    }

    /// For tests: returns when all started work is done.
    func settle() async {
        while let current = work {
            await current.value
            if work == current { work = nil }
        }
        await engineWork?.value
        await pasteEnd?.value
    }

    func enqueue(_ piece: @escaping @MainActor () async -> Void) {
        let previous = work
        work = Task {
            await previous?.value
            await piece()
        }
    }

    // MARK: Recording

    func start() {
        run += 1
        let id = run
        isPaneOpen = false
        brokeEarly = false
        forgetPlace()
        if pasteRoll != nil { pasteRoll = nil }
        scope.clear()
        // Read before anything can move the focus.
        let field = ports.focus.focusedField()
        inputs = (ports.focus.inputCount, nil)
        missingField = nil
        isHeldTextHidden = false
        // The search of a start that failed may still run.
        target?.cancel()
        isPrivate = isSecure(field)
        target = findTarget(field, app: ports.focus.frontApp())
        phase = .starting
        enqueue { [weak self] in await self?.open(id) }
    }

    func isSecure(_ field: Field?) -> Bool { field?.isSecure == true || ports.focus.isKeyboardProtected }

    /// An Electron app shows its fields only when asked, and some time later. The app must stay in front.
    private func findTarget(_ field: Field?, app: Int32?) -> Task<Field?, Never> {
        if let field, field.isEditable || field.isSecure { return Task { field } }
        guard ports.permissions.accessibility, let app else { return Task { field } }
        let kind = ports.focus.frontAppKind()
        for method in kind.switches(before: 0) { ports.focus.reveal(method) }
        // An app that hangs makes each look slow, so the clock counts too.
        let end = ContinuousClock.now + .seconds(6)
        return Task { [ports] in
            var last = field
            for look in 0..<kind.looks where ContinuousClock.now < end {
                if look > 0 {
                    for method in kind.switches(before: look) { ports.focus.reveal(method) }
                }
                await ports.pause(.milliseconds(50))
                guard !Task.isCancelled else { return nil }
                guard ports.focus.frontApp() == app else { return miss(.otherApp) }
                last = ports.focus.focusedField()
                guard let last, last.isEditable || last.isSecure else { continue }
                // This app knows its fields at once, so one that comes later was opened after the start, such as the
                // field for a speaker's name. Not a question of `inputCount`: not every stop counts there.
                if last.isOwn, !last.isSecure { return miss(.lateAfterInput) }
                // In the first second, as ever, it is the field of the start.
                let isOfTheStart = look < 20 && kind != .own
                return isOfTheStart || last.isSecure || !hasInputSinceStart ? last : miss(.lateAfterInput)
            }
            return miss(last.map { .notEditable(role: $0.role) } ?? .noElement)
        }
    }

    /// Without this a field that the user clicked during a long search would pass for the one of the start.
    /// The stop itself is one key press or click.
    private var hasInputSinceStart: Bool {
        if let stop = inputs.stop { return stop - inputs.start > 1 || ports.focus.inputCount != stop }
        return ports.focus.inputCount != inputs.start
    }

    private func miss(_ why: MissingField) -> Field? {
        missingField = why
        return nil
    }

    private func open(_ id: Int) async {
        guard id == run, await microphoneIsAllowed(id), await engineIsReady(id) else { return }
        let broke: @MainActor () -> Void = { [weak self] in self?.broke(id) }
        do {
            let sound = try await ports.microphone.start(levels: { [weak self] in self?.show($0, id) }, broke: broke)
            guard id == run else { return }
            do {
                try await transcriber.begin(sound, broke: broke)
            } catch {
                guard id == run else { return }
                ports.log.note(.recognitionFailed(code: (error as NSError).code))
                await closeMicrophone().value
                if id == run { phase = .notice(.recognitionFailed) }
                return
            }
        } catch {
            guard id == run else { return }
            ports.log.note(.microphoneFailed(code: (error as NSError).code))
            phase = .notice(.microphoneFailed)
            return
        }
        guard id == run else { return }
        ports.log.note(.started)
        recordingStart = .now
        phase = .recording
        if brokeEarly { stop(early: true) }
    }

    /// macOS asks only here, at the first recording. The question takes the focus, so the user starts again.
    private func microphoneIsAllowed(_ id: Int) async -> Bool {
        switch ports.permissions.microphone {
        case .granted: return true
        case .denied: phase = .notice(.microphoneMissing)
        case .notAsked:
            let granted = await ports.permissions.askForMicrophone()
            if id == run { phase = .notice(granted ? .microphoneReady : .microphoneMissing) }
        }
        return false
    }

    /// The microphone opens only for an engine that can use the sound now. After a wait the user starts again
    /// themselves, so that it never opens at a moment they do not expect.
    private func engineIsReady(_ id: Int) async -> Bool {
        let found = await transcriber.model()
        guard id == run else { return false }
        model = found
        switch found {
        case .ready: return true
        case .unsupported: phase = .notice(.languageUnsupported)
        case .needsDownload: phase = .notice(.notReady)
        case .needsPreparing:
            phase = .preparing
            let isReady = await prepareEngine()
            if id == run { phase = .notice(isReady ? .modelReady : .notReady) }
        }
        return false
    }

    private func show(_ new: Levels, _ id: Int) {
        guard id == run, phase == .recording || phase == .starting else { return }
        scope.receive(new)
    }

    private func broke(_ id: Int) {
        guard id == run else { return }
        brokeEarly = true
        if phase == .recording { stop(early: true) }
    }

    /// `early`: the sound or the recognition ended by itself. The user did not ask for an insertion then.
    /// `isLocked`: a sleep, a lock or a dark screen. Nobody can be asked then, so the text is private.
    private func stop(early: Bool, isLocked: Bool = false) {
        let id = run, stopped = ContinuousClock.now
        inputs.stop = ports.focus.inputCount
        if early { brokeEarly = true }
        // Together with the phase, so that no picture is between the wave and the lines.
        pasteRoll = PasteRoll(began: .now)
        phase = .transcribing
        ports.log.note(.stopped)
        if ports.focus.isKeyboardProtected { isPrivate = true }
        // Asked at the stop, answered later: an app that hangs holds neither the lines nor the end of the capture.
        let password = isLocked ? Task<SecureAnswer, Never> { .unknown } : askForPassword()
        enqueue { [weak self] in await self?.deliver(id, stopped, password) }
    }

    /// Another app in front at the end of the check: it is not sure which one was asked.
    private func askForPassword() -> Task<SecureAnswer, Never> {
        // Without the permission macOS answers nothing at all; the protected keyboard is then the only sign, as at the start.
        guard ports.permissions.accessibility else { return Task { .noPassword } }
        let focus = ports.focus, front = focus.frontApp(), answer = focus.askForSecureField()
        return Task {
            let found = await answer.value
            return found == .noPassword && focus.frontApp() != front ? .unknown : found
        }
    }

    /// `password`: whether a password field had the focus at the stop.
    private func deliver(_ id: Int, _ stopped: ContinuousClock.Instant, _ password: Task<SecureAnswer, Never>) async {
        guard id == run else { return }
        await closeMicrophone().value
        guard id == run else { return }
        let transcript = await transcriber.finish()
        let seconds = stopped.duration(to: .now) / .seconds(1)
        let field = await target?.value, answer = await password.value
        guard id == run else { return }
        if answer != .noPassword { isPrivate = true }
        if answer == .unknown { ports.log.note(.passwordUnknown) }
        // From here on there is only this text: in the field, in the pane and in the list.
        let text = words.vocabulary.applied(to: singleLine(transcript.text))
        guard !text.isEmpty else {
            ports.log.note(.nothingHeard)
            phase = .notice(transcript.isComplete || transcript.isTooLong ? .nothingHeard : .recognitionFailed)
            return
        }
        if field?.isSecure == true { isPrivate = true }
        guard transcript.isComplete, !brokeEarly else {
            let reason = transcript.isTooLong ? Reason.tooLong : .stoppedEarly
            let listed = isPrivate ? nil : remember(text, seconds)
            hold(text, reason, listed)
            if listed != nil { dictationEnded(transcript.numbers, kept: reason) }
            return
        }
        if isSecure(ports.focus.focusedField()) { isPrivate = true }
        guard !transcript.isUncertain else {
            let reason = transcript.mayMissWords ? Reason.noPause : transcript.isOnlyTooQuiet ? .tooQuiet : .uncertain
            let listed = isPrivate ? nil : remember(text, seconds)
            hold(text, reason, listed)
            // In the order of the names, because a set has none.
            for doubt in Doubt.allCases where transcript.doubts.contains(doubt) { ports.log.note(.doubt(doubt)) }
            if listed != nil { dictationEnded(transcript.numbers, kept: reason) }
            return
        }
        insertion.begin()
        phase = .inserting
        let isLate = field == nil && missingField != .lateAfterInput && missingField != .otherApp
            && ports.focus.focusedField()?.isEditable == true
        let reason = await insertion.insert(text, into: field)
        if reason != .noField { missingField = nil } else if isLate { missingField = .tooLate }
        let id = isPrivate || reason == .secureField ? nil : remember(text, seconds)
        finish(text, reason, id, hasField: field != nil)
        if id != nil { dictationEnded(transcript.numbers, kept: reason) }
    }

    /// After an insertion; no reason means that the text arrived. `id` is its entry in the list.
    func finish(_ text: String, _ reason: Reason?, _ id: Int?, hasField: Bool) {
        endPaste(arrived: reason == nil)
        guard let reason else {
            history.mark(id, kept: nil)
            ports.log.note(.inserted)
            phase = .idle
            return
        }
        hold(text, reason, id)
        if reason == .noField { ports.log.note(.noField(missingField?.cause ?? (hasField ? .noLongerEditable : .noElement))) }
    }

    private func remember(_ text: String, _ seconds: Double) -> Int {
        history.add(text, at: .now, engine: engine, seconds: seconds)
    }

    private func hold(_ text: String, _ reason: Reason, _ id: Int?) {
        ports.log.note(reason == .unconfirmed ? .unconfirmed : .held(reason))
        isBlockedByHeldText = false
        heldCopy = nil
        heldID = id
        // Never back to false here: a failed Insert keeps a hidden text hidden. Not a question of the protected keyboard:
        // the login window has it while the Mac is locked.
        if isPrivate || reason == .secureField { hideHeldText() }
        history.mark(id, kept: reason)
        phase = .held(text, reason)
        heldSignals += 1
    }

    /// The notice moves to where the user is now, which can be a password field.
    private func refuseForHeldText() {
        lookForPasswordField()
        isBlockedByHeldText = true
        heldSignals += 1
    }
}
