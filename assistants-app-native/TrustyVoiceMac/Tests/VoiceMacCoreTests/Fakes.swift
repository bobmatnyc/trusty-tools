import Foundation
@testable import VoiceMacCore

@MainActor final class FakeHotKeys: HotKeys {
    var refused: Set<String> = []
    private(set) var keys: [HotKeyID: (code: UInt16, modifiers: Shortcut.Modifiers, action: @MainActor () -> Void)] = [:]

    static func name(_ code: UInt16, _ modifiers: Shortcut.Modifiers) -> String { "\(code)/\(modifiers.rawValue)" }

    func register(_ id: HotKeyID, keyCode: UInt16, modifiers: Shortcut.Modifiers,
                  action: @escaping @MainActor () -> Void) -> Bool {
        keys[id] = nil
        guard !refused.contains(Self.name(keyCode, modifiers)) else { return false }
        keys[id] = (keyCode, modifiers, action)
        return true
    }
    func unregister(_ id: HotKeyID) { keys[id] = nil }

    /// A key press anywhere on the Mac. True when the app took it from the app in front.
    @discardableResult func press(_ code: UInt16, _ modifiers: Shortcut.Modifiers = []) -> Bool {
        guard let key = keys.values.first(where: { $0.code == code && $0.modifiers == modifiers }) else { return false }
        key.action()
        return true
    }
}

@MainActor final class FakePermissions: Permissions {
    var microphone = Permission.granted
    var answer = true
    var asked = 0
    var accessibility = true
    func askForMicrophone() async -> Bool {
        asked += 1
        microphone = answer ? .granted : .denied
        return answer
    }
}

/// A Mac with one clipboard and some text fields.
@MainActor final class FakeMac: FocusReader, Clipboard, PasteKey {
    struct TextField { var text = "", isSecure = false, isEditable = true, isReadable = true }
    /// Looks for the cue; after so many of them the field shows.
    var placeLooks = 0, placeLooksUntilShown = 0
    func focusedPlace() -> FocusedPlace? {
        placeLooks += 1
        if isRevealed, let hidden { focused = hidden }
        guard placeLooks > placeLooksUntilShown, let focused, let field = fields[focused] else { return nil }
        return FocusedPlace(role: "AXTextArea", isSecure: field.isSecure, canSetValue: field.isEditable, canSetSelection: field.isEditable)
    }
    var fields: [Int: TextField] = [1: TextField(), 2: TextField()]
    var focused: Int? = 1
    /// The fields in the windows of this app.
    var own: Set<Int> = []
    var app: Int32? = 10
    var isKeyboardProtected = false
    /// A field that shows only after `revealFields`, and after that many further looks.
    var hidden: Int?
    var looksUntilShown = 0
    private var isRevealed = false
    /// Key presses and clicks of the user so far.
    var inputCount = 0
    /// So many of the next looks get no answer, as from an app that is busy.
    var emptyLooks = 0
    var looks = 0
    /// Run while the app in front looks for its answer.
    var whenLooked: () -> Void = {}
    var clipboard: ClipboardContent = [[("public.utf8-plain-text", Data("old".utf8)), ("public.html", Data("<b>old</b>".utf8))],
                                       [("public.png", Data([1, 2, 3]))]]
    var changeCount = 5
    var isReadable = true
    var acceptsKey = true
    var ignoresPaste = false
    var presses = 0
    /// Run while the clipboard is read, after it was read, and after the text was put there.
    var whenRead: () -> Void = {}
    var afterRead: () -> Void = {}
    var whenWritten: () -> Void = {}
    var whenPressed: () -> Void = {}
    private(set) var transient: [String] = []

    func focusedField() -> Field? {
        looks += 1
        whenLooked()
        if emptyLooks > 0 {
            emptyLooks -= 1
            return nil
        }
        if isRevealed, let hidden {
            if looksUntilShown == 0 { focused = hidden } else { looksUntilShown -= 1 }
        }
        guard let focused, let field = fields[focused] else { return nil }
        return Field(id: focused, isSecure: field.isSecure, isEditable: field.isEditable,
                     mark: field.isReadable ? field.text.hashValue : nil,
                     role: field.isEditable ? "AXTextArea" : "AXGroup", isOwn: own.contains(focused))
    }
    /// The check for a password field gets an error or a time-out from macOS.
    var checkFails = false
    /// Run between the two looks of the check.
    var betweenChecks: () -> Void = {}
    /// Set to hold the next `askForSecureField` until `answer`, as an app that hangs. Its answer is late then.
    var hangs = false
    private var asking: CheckedContinuation<Void, Never>?
    var isAsked: Bool { asking != nil }
    func answer() {
        hangs = false
        asking?.resume()
        asking = nil
    }
    /// Reads the field in its task, as the real one does, and not at the call.
    func askForSecureField() -> Task<SecureAnswer, Never> {
        let isLate = hangs, inputs = inputCount
        return Task {
            if isLate { await withCheckedContinuation { asking = $0 } }
            var isSecond = false
            return PasswordCheck.answer(elapsed: { isLate ? .seconds(1) : .zero }, inputs: { inputCount - inputs },
                                        isSame: { $0 == $1 }) {
                if isSecond { betweenChecks() }
                isSecond = true
                return lookForPassword()
            }
        }
    }
    private func lookForPassword() -> FocusLook<Int> {
        if checkFails { return .failed }
        guard emptyLooks == 0, let focused, let field = fields[focused] else { return .nothing }
        return .found(focused, isPassword: field.isSecure)
    }
    func frontApp() -> Int32? { app }
    var kind = AppKind.electron
    private(set) var switches: [FieldSwitch] = []
    /// How long each of them may take.
    private(set) var switchLimits: [Float] = []
    /// The switch this app understands; nil when any will do.
    var understood: FieldSwitch?
    func frontAppKind() -> AppKind { kind }
    func reveal(_ method: FieldSwitch, within seconds: Float) {
        switches.append(method)
        switchLimits.append(seconds)
        if understood == nil || understood == method { isRevealed = true }
    }

    func content() -> ClipboardContent? {
        whenRead()
        defer { afterRead() }
        return isReadable ? clipboard : nil
    }
    /// macOS does not take the text.
    var refusesText = false
    func writeTransient(_ text: String) -> Bool {
        guard !refusesText else { return false }
        transient.append(text)
        put([[("public.utf8-plain-text", Data(text.utf8))]])
        whenWritten()
        return true
    }
    func write(_ text: String) -> Bool {
        put([[("public.utf8-plain-text", Data(text.utf8))]])
        return true
    }
    func restore(_ content: ClipboardContent) { put(content) }
    func put(_ content: ClipboardContent) { clipboard = content; changeCount += 1 }

    func press() -> Bool {
        presses += 1
        guard acceptsKey else { return false }
        if !ignoresPaste, let focused { fields[focused]?.text += String(decoding: clipboard[0][0].data, as: UTF8.self) }
        whenPressed()
        return true
    }
    var clipboardText: String { clipboard.first?.first.map { String(decoding: $0.data, as: UTF8.self) } ?? "" }
    var hasOldClipboard: Bool {
        clipboard.count == 2 && clipboard[0].map(\.type) == ["public.utf8-plain-text", "public.html"]
            && clipboardText == "old" && clipboard[1][0].data == Data([1, 2, 3])
    }
}

struct FakeSound: Sound {}

/// Waits for `done`, at most ten seconds of real time: a busy Mac may be slow, but a test must end.
func eventually(isolation: isolated (any Actor)? = #isolation, _ done: () async -> Bool) async {
    let end = ContinuousClock.now + .seconds(10)
    while await !done(), .now < end { try? await Task.sleep(for: .milliseconds(1)) }
}
struct FakeError: Error {}

@MainActor final class FakeMicrophone: Microphone {
    var starts = 0
    var isOpen = false
    var fails = false
    var levels: (@MainActor (Levels) -> Void)?
    var broke: (@MainActor () -> Void)?
    func start(levels: @escaping @MainActor (Levels) -> Void,
               broke: @escaping @MainActor () -> Void) async throws -> any Sound {
        starts += 1
        if fails { throw FakeError() }
        isOpen = true
        self.levels = levels
        self.broke = broke
        return FakeSound()
    }
    /// Set to make the next `stop` wait until `releaseStop`.
    var nextStopHangs = false
    private var stopping: CheckedContinuation<Void, Never>?
    var isStopping: Bool { stopping != nil }
    func releaseStop() {
        stopping?.resume()
        stopping = nil
    }
    @discardableResult func stop() -> Task<Void, Never> {
        isOpen = false
        let hangs = nextStopHangs
        nextStopHangs = false
        return Task { if hangs { await withCheckedContinuation { stopping = $0 } } }
    }
}

@MainActor final class FakeTranscriber: Transcriber {
    var state = SpeechModel.ready
    var transcript = Transcript(text: "secret words", isComplete: true)
    var beginFails = false
    var downloadFails = false
    /// Set to make `finish` wait until `cancel`.
    var hangs = false
    /// Set to make `begin` wait until `releaseBegin`; even `cancel` does not end it.
    var beginHangs = false
    private var beginning: CheckedContinuation<Void, Never>?
    var isBeginning: Bool { beginning != nil }
    func releaseBegin() {
        beginning?.resume()
        beginning = nil
    }
    private var waiting: CheckedContinuation<Void, Never>?
    var isFinishing: Bool { waiting != nil }
    var cancels = 0
    /// Number of the session that listens now, and of those that a cancel ended.
    private(set) var active: Int?
    private(set) var cancelled: [Int] = []
    private var sessions = 0

    func releaseFinish() {
        waiting?.resume()
        waiting = nil
    }

    func model() async -> SpeechModel { state }

    private(set) var downloads = 0, prepares = 0, unloads = 0
    /// Set to make `download` or `prepare` wait for its release; a cancel does not end the wait.
    var downloadHangs = false, prepareHangs = false
    var prepareError: (any Error)?
    /// Set for an engine with files of its own.
    var removableBytes: Int64?
    private var held: [CheckedContinuation<Void, Never>] = []
    func releaseModel() {
        downloadHangs = false
        prepareHangs = false
        held.forEach { $0.resume() }
        held = []
    }
    func download(_ progress: @escaping @MainActor (Double) -> Void) async throws {
        downloads += 1
        progress(0.5)
        if downloadHangs { await withCheckedContinuation { held.append($0) } }
        try Task.checkCancellation()
        if downloadFails { throw FakeError() }
        state = .ready
    }
    func prepare() async throws {
        prepares += 1
        if prepareHangs { await withCheckedContinuation { held.append($0) } }
        if let prepareError { throw prepareError }
        state = .ready
    }
    func unload() {
        unloads += 1
        if state == .ready, removableBytes != nil { state = .needsPreparing }
    }
    func remove() async throws { state = .needsDownload(bytes: removableBytes) }

    func begin(_ sound: any Sound, broke: @escaping @MainActor () -> Void) async throws {
        if beginFails { throw FakeError() }
        sessions += 1
        active = sessions
        if beginHangs { await withCheckedContinuation { beginning = $0 } }
    }
    func finish() async -> Transcript {
        if hangs { await withCheckedContinuation { waiting = $0 } }
        return transcript
    }
    @discardableResult func cancel() -> Task<Void, Never> {
        cancels += 1
        if let active { cancelled.append(active) }
        active = nil
        waiting?.resume()
        waiting = nil
        return Task {}
    }
}

@MainActor final class FakeStore: SettingsStore {
    var shortcut = Shortcut.optionW
    var clashNoteAnswered = true
    var engine = EngineID.apple
    var viewMode = ViewMode.mini
    var section = FullSection.dictation
    var clearness: Double?
    var noticedBuild = 0
}

@MainActor final class FakeLog: EventLog {
    var events: [LogEvent] = []
    func note(_ event: LogEvent) { events.append(event) }
}

/// Lets a test decide what happens before the app goes on after a pause, and how late it is then.
@MainActor final class FakePause {
    /// Stands still unless a test moves it, so that a busy Mac changes no result.
    var now = ContinuousClock.now
    var isHeld = false
    private var waiting: [CheckedContinuation<Void, Never>] = []
    var isWaiting: Bool { !waiting.isEmpty }
    var waits: Int { waiting.count }
    func pause() async {
        if isHeld { await withCheckedContinuation { waiting.append($0) } } else { await Task.yield() }
    }
    func release() {
        isHeld = false
        waiting.forEach { $0.resume() }
        waiting = []
    }
}

/// The app on a fake Mac.
@MainActor final class Rig {
    let keys = FakeHotKeys(), permissions = FakePermissions(), mac = FakeMac()
    let microphone = FakeMicrophone(), transcriber = FakeTranscriber(), parakeet = FakeTranscriber(), log = FakeLog()
    let whisper = FakeTranscriber(), pauses = FakePause()
    let store: any SettingsStore
    let vocabulary: FakeVocabularyStore
    let app: DictationController

    init(store: any SettingsStore = FakeStore(), prepare: (FakeHotKeys) -> Void = { _ in },
         second: (any Transcriber)? = nil, third: (any Transcriber)? = nil,
         vocabulary: FakeVocabularyStore = FakeVocabularyStore()) {
        self.store = store
        self.vocabulary = vocabulary
        let apple = transcriber, second = second ?? parakeet, third = third ?? whisper
        prepare(keys)
        app = DictationController(.init(
            hotKeys: keys, permissions: permissions, focus: mac, clipboard: mac, pasteKey: mac, microphone: microphone,
            transcriber: { [.parakeet: second, .whisper: third][$0] ?? apple }, store: store, vocabulary: vocabulary, log: log,
            pause: { [pauses] _ in await pauses.pause() }, now: { [pauses] in pauses.now }))
    }
    /// Time for work that may never end, so that a test fails instead of waiting for ever.
    func wait(until done: () -> Bool) async { await eventually { done() } }
    func fake(_ engine: EngineID) -> FakeTranscriber {
        switch engine {
        case .apple: transcriber
        case .parakeet: parakeet
        case .whisper: whisper
        }
    }
    /// Time for work that should change nothing.
    func letOthersRun() async { try? await Task.sleep(for: .milliseconds(50)) }
    func optionW() async { keys.press(13, .option); await app.settle() }
    func escape() async { keys.press(53); await app.settle() }
    func record() async { await optionW() }
}
