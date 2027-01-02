import Observation

/// The two testers of the Beta section.
public enum BetaTester: String, CaseIterable, Sendable {
    case conversation, meeting
    public var name: String { self == .conversation ? "Conversation" : "Meeting" }
}

/// Why a tester is asked to end.
public enum TesterEnd: Equatable, Sendable {
    /// The dictation shortcut, or Start in a menu. It starts no dictation while a tester has the microphone.
    case shortcut
    /// Full was closed or changed to Mini.
    case fullClosed
    /// Full went into the Dock, was hidden, or is on another Space.
    case fullAway
    /// The Mac sleeps, its screen is dark or locked, or another user is in front.
    case asleep
    case quit
}

/// Why: a dictation and the testers must never use the microphone at the same time.
/// What: one holder at a time. A tester takes the microphone before it opens it, and gives it back after it is closed; a
/// dictation cannot start in between. As long as there is a holder, the robot in the menu bar has its red point.
/// `onEnd` hears of each end too, whoever has the microphone.
/// Test: `MicrophoneDeskTests`
@MainActor @Observable public final class MicrophoneDesk {
    public private(set) var holder: BetaTester?
    @ObservationIgnored private var end: (@MainActor (TesterEnd) -> Void)?
    /// #14807: for what must end without a holder too: the session with the assistant. It is called after the holder's `end`.
    @ObservationIgnored public var onEnd: (@MainActor (TesterEnd) -> Void)?
    /// Set by `DictationController`.
    @ObservationIgnored var isDictating: @MainActor () -> Bool = { false }

    public init() {}

    /// False while a dictation runs or the other tester has it. `end` closes the microphone at once, and then the tester calls
    /// `giveBack`. A meeting may go on after `.fullAway` and `.shortcut`, but not after the others. It can be called twice.
    public func take(_ tester: BetaTester, end: @escaping @MainActor (TesterEnd) -> Void) -> Bool {
        guard holder == nil, !isDictating() else { return false }
        holder = tester
        self.end = end
        return true
    }

    public func giveBack(_ tester: BetaTester) {
        guard holder == tester else { return }
        holder = nil
        end = nil
    }

    func askToEnd(_ why: TesterEnd) {
        end?(why)
        onEnd?(why)
    }
}
