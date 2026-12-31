import Foundation
import Observation

/// Why: a kept text that nobody sees looks like a missed field.
/// What: which one place shows a kept text, and what its buttons do. Nothing here happens by itself, and no key belongs to
/// Mini or the notice.
/// Test: `HeldNoticeTests`, `HeldFaceTests`
extension DictationController {
    /// Mini shows it in the place of the wave. Full shows it too, but only a user who works in Full looks at it. While they
    /// work elsewhere, the notice floats over the app in front.
    public var heldPlace: HeldPlace? {
        guard case .held = phase else { return nil }
        if isMiniVisible { return .mini }
        return fullHasKeyboard || isEditedInFull ? .full : .notice
    }

    public var needsHeldNotice: Bool { heldPlace == .notice }

    /// Nil when Mini shows no kept text.
    public var heldWords: HeldWords? {
        guard heldPlace == .mini, case .held(_, let reason) = phase else { return nil }
        let missing = missingInsert
        var lines = isBlockedByHeldText
            ? ["This text waits first.", missing == nil ? "Insert, copy or discard it." : "No Insert: copy or discard it."]
            : [reason.faceLine, missing?.faceLine ?? reason.faceStep]
        if let heldCopy { lines[1] = heldCopy.line }
        return HeldWords(title: reason.faceTitle, lines: lines, text: heldTextShown, missingInsert: missing)
    }

    /// The Close button of the pane. A kept text in Mini beside it stays.
    public func closePane() {
        if case .held = phase { isPaneOpen = false } else { dismiss() }
        isHistoryOpen = false
    }

    /// The notice floats over another app, so it shows only the kept text, whatever panel is open. The panel comes back after it.
    public var isListInPane: Bool { isHistoryOpen && !needsHeldNotice }
    public var isEngineInPane: Bool { isPaneOpen && !needsHeldNotice }

    /// Not when the text may be in the field already: it could go in twice. Not blindly either, while the text is hidden.
    public var missingInsert: MissingInsert? {
        guard case .held(_, let reason) = phase else { return nil }
        if isHeldTextHidden { return .hidden }
        if reason == .unconfirmed { return .mayHaveArrived }
        return draft == nil ? nil : .shortcutIsEdited
    }

    public var canInsertHeldText: Bool {
        guard case .held = phase else { return false }
        return missingInsert == nil
    }

    /// The Insert button: into the field that has the focus at this click. Neither Mini nor the notice takes the focus from it.
    public func insertHeldText() {
        guard canInsertHeldText, case .held(let text, let old) = phase else { return }
        let field = ports.focus.focusedField(), oldMissing = missingField
        missingField = nil
        isInsertingHeldText = true
        isQuitAsked = false
        insertion.begin()
        phase = .inserting
        enqueue { [weak self] in
            guard let self else { return }
            let reason = await insertion.insert(text, into: field)
            isInsertingHeldText = false
            if reason == .noField { missingField = field.map { MissingField.notEditable(role: $0.role) } ?? MissingField.noElement }
            // A sleep, a lock or a quit before the key press: nothing is new, so the text is kept for the reason it had.
            if reason == .stoppedEarly { missingField = oldMissing }
            finish(text, reason == .stoppedEarly ? old : reason, heldID, hasField: field != nil)
            if isQuitAsked {
                if reason == nil { phase = .notice(.quitWaited) } else { isBlockedByHeldText = true }
            }
        }
    }

    /// The Copy button. The text stays, so that each click copies all of it again. Only a hidden text goes with its copy: it
    /// may be a password. Returns what VoiceOver says, for each click.
    /// Test: `HeldCopyTests`
    @discardableResult public func copyHeldText() -> String? {
        guard case .held(let text, _) = phase else { return nil }
        guard ports.clipboard.writeTransient(text) else {
            heldCopy = .failed
            return HeldCopy.failed.line
        }
        var times = 1
        if case .done(let before)? = heldCopy { times += before }
        let copy = HeldCopy.done(times: times)
        heldCopy = copy
        isBlockedByHeldText = false
        if isHeldTextHidden { dismiss() }
        return copy.line
    }

    /// The user has the text, so it holds up neither a new recording nor a quit.
    var isHeldTextCopied: Bool {
        guard case .held = phase else { return false }
        return heldCopy != nil && heldCopy != .failed
    }

    /// Nil while it is hidden, in Full too.
    public var heldTextShown: String? {
        guard case .held(let text, _) = phase, !isHeldTextHidden else { return nil }
        return text
    }

    /// The user can go to a password field while the text is shown. macOS does not tell, so the app asks again and
    /// again; not while the Mac is locked, because the login window protects the keyboard then.
    public func lookForPasswordField() {
        guard heldTextShown != nil, isSecure(ports.focus.focusedField()) else { return }
        hideHeldText()
    }

    func hideHeldText() {
        isHeldTextHidden = true
        history.hide(heldID)
    }

    /// For VoiceOver. Without the text itself, which other people could hear.
    public var heldAnnouncement: String? {
        guard case .held(_, let reason) = phase else { return nil }
        return [reason.title + ".", reason.line, missingInsert?.spoken, blockedLine].compactMap { $0 }.joined(separator: " ")
    }

    /// Why a start did nothing.
    public var blockedLine: String? {
        guard isBlockedByHeldText else { return nil }
        let why = isHeldTextSaved ? "" : ", because it is not in Past Transcriptions"
        return "This text waits first\(why): \(canInsertHeldText ? "insert, copy" : "copy") or discard it."
    }

    /// Looked up in the list at each call. The user can empty the list, and a text near a password field is never in it.
    public var isHeldTextSaved: Bool {
        guard case .held(let text, _) = phase else { return false }
        return history.has(text, id: heldID)
    }

    /// The shortcut. A kept text that is safe in the list makes room for a new recording; any other one waits first, as
    /// with the buttons and the menu. A copied one waits for nothing and gets no orange point in the list.
    /// The new recording gets its own target, and nothing inserts the old text later.
    func pressShortcut() {
        guard !ignoresForQuestion() else { return }
        guard draft == nil, desk.holder == nil, isHeldTextSaved, !isHeldTextCopied else { return toggle() }
        history.setWaiting(heldID, true)
        heldID = nil
        isQuitRefused = false
        isBlockedByHeldText = false
        start()
    }

    /// Another kept text whose notice made room, and which the user has not copied since.
    public var hasEarlierText: Bool { history.entries.contains { $0.isWaiting } }

    /// The list goes with the app, so a quit asks for such a text too.
    func refusesQuitForEarlierText() -> Bool {
        isQuitRefused = hasEarlierText
        if isQuitRefused { openHistory() }
        return isQuitRefused
    }

    public var quitLine: String? {
        isQuitRefused && hasEarlierText ? "Before you quit, copy or remove the texts with an orange point: they were not inserted." : nil
    }
}

/// The one place that shows a kept text to the user now.
public enum HeldPlace: Equatable, Sendable { case mini, notice, full }

/// Why: a second copy looks like the first one unless the words change.
/// What: what Copy did, as the user reads and hears it. The number makes each copy a new line.
/// Test: `HeldCopyTests`
public enum HeldCopy: Equatable, Sendable {
    case done(times: Int), failed

    public var line: String {
        switch self {
        case .done(let times): times == 1 ? "Copied." : "Copied \(times) times."
        case .failed: "Not copied. Try again."
        }
    }
}

/// Why a kept text has no Insert.
public enum MissingInsert: Equatable, Sendable { case hidden, mayHaveArrived, shortcutIsEdited }

/// All that Mini says about a kept text.
public struct HeldWords: Equatable, Sendable {
    public static let hiddenLine = "Hidden: a password field may be near."
    /// In the place of the second line, after a click that came too early.
    public static let earlyLine = "One moment, then click again."
    public let title: String
    /// What happened, and what the user can do.
    public let lines: [String]
    /// Nil while it is hidden.
    public let text: String?
    public let missingInsert: MissingInsert?
}

/// Why: the notice comes by itself, and a click that the user has begun to aim at the app below must not insert or
/// discard a text.
/// What: clicks count only half a second after the notice appeared, moved or changed. Times are seconds of system uptime,
/// as in an event, so a click made early does not count when the app handles it late.
/// Test: `HeldNoticeTests`
public struct NoticeClicks: Sendable {
    public static let wait = 0.5
    private var movedAt: Double?

    public init() {}
    public mutating func moved(at time: Double) { movedAt = time }
    public func counts(at time: Double) -> Bool { movedAt.map { time - $0 >= Self.wait } ?? true }
}

/// Why: a click on the buttons in Mini that does nothing yet must not look like one that failed.
/// What: `NoticeClicks` for the buttons in Mini, and what the user sees of it: whether the buttons are ready, and for a moment
/// that a click came too early. A signal is a value of `heldSignals`; one that Mini has not told here yet is never ready.
/// Test: `HeldFaceTests`
@MainActor @Observable public final class HeldControls {
    /// Seconds in which the line about an early click stays.
    static let answer = 1.2
    public private(set) var wasEarly = false
    private var ready: Int?
    @ObservationIgnored private var shown: Int?
    @ObservationIgnored private var clicks = NoticeClicks()
    @ObservationIgnored private var wait: Task<Void, Never>?
    @ObservationIgnored private var answering: Task<Void, Never>?
    @ObservationIgnored private let pause: @MainActor (Duration) async -> Void

    public init(pause: @escaping @MainActor (Duration) async -> Void) { self.pause = pause }

    public func isReady(_ signal: Int) -> Bool { ready == signal }

    /// The text came into Mini, changed or moved with it. `time` is the system uptime.
    public func came(_ signal: Int, at time: Double) {
        gone()
        shown = signal
        clicks.moved(at: time)
        wait = Task { [weak self, pause] in
            await pause(.seconds(NoticeClicks.wait))
            guard !Task.isCancelled else { return }
            self?.ready = signal
        }
    }

    public func gone() {
        wait?.cancel()
        answering?.cancel()
        shown = nil
        ready = nil
        wasEarly = false
    }

    /// Whether a click counts. One that does not is answered.
    public func takes(clickAt time: Double, _ signal: Int) -> Bool {
        if shown == signal, clicks.counts(at: time) { return true }
        wasEarly = true
        answering?.cancel()
        answering = Task { [weak self, pause] in
            await pause(.seconds(Self.answer))
            guard !Task.isCancelled else { return }
            self?.wasEarly = false
        }
        return false
    }
}
