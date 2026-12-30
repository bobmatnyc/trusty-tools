import Foundation

/// Mini is the round face, Full the window.
public enum ViewMode: String, Sendable { case mini, full }

/// What Full shows. The names of the parts are here so that the menu and the window agree.
public enum FullSection: String, CaseIterable, Sendable {
    case dictation, file, history, words, beta

    public var name: String {
        switch self {
        case .dictation: "Voice Typing"
        case .file: "Sound File"
        case .history: "Past Transcriptions"
        case .words: "Words"
        case .beta: "Beta"
        }
    }
}

/// The one large button of both views.
/// The small buttons of the face that open a panel; the number is their place in `FaceLayout`.
public enum PanelButton: Int, Sendable { case engine = 0, shortcut = 1, history = 3 }
public enum MainButton: Equatable, Sendable { case start, stop, busy }

public enum MenuSign: Equatable, Sendable { case none, recording, message }

/// Why: Mini and Full are two views of one session.
/// What: which of them is on the screen. Nothing here touches the recording, the engine, the shortcut or its draft,
/// the texts or the target field.
/// Test: `ViewModeTests`
extension DictationController {
    /// The user's view is Full, and they have not closed it. Neither a dictation nor another app in front changes this.
    public var isFullOpen: Bool { viewMode == .full && isViewOpen }

    /// Open, and not in the Dock, hidden or on another Space; other windows can still cover it. Never together with
    /// `isMiniVisible`.
    public var isFullVisible: Bool { isFullOpen && !isFullAway }

    /// With no view open, the face still comes up while something happens, so that no recording runs unseen. In the same
    /// way it stands in for Full while that is away.
    public var isMiniVisible: Bool {
        if isFullOpen { return isFullAway && (phase != .idle || draft != nil) }
        return isViewOpen || isPaneVisible
    }

    /// What the robot in the menu bar shows while Full is open or a tester runs, because another window can cover it.
    public var menuSign: MenuSign {
        // A tester goes on with the microphone while Full is covered, or, for a meeting, away.
        if desk.holder != nil { return .recording }
        guard isFullVisible else { return .none }
        switch phase {
        case .recording: return .recording
        case .notice, .held: return .message
        case .idle, .starting, .preparing, .transcribing, .inserting: return .none
        }
    }

    /// A running meeting gets a small panel while Full is not seen, because the menu bar with its red point can be hidden
    /// by an app that fills the screen. Test: `MeetingPanelTests`
    public var needsMeetingPanel: Bool { desk.holder == .meeting && !(isFullVisible && !isFullCovered) }

    /// The menu bar, the Dock and the app switcher belong to Full. The file panel is the first step to it: an app that is
    /// in front already may show its menu bar only after another app was in front.
    public var needsMenuBar: Bool { isFullOpen || isChoosingFile }

    /// Whether this app is an ordinary one with menu bar and Dock icon; `now` is what it is at present. The change can move
    /// the keyboard, so it waits until a dictation has reached its field, and until an edit of the shortcut has ended.
    public func isOrdinaryApp(now: Bool) -> Bool {
        switch phase {
        case .starting, .preparing, .recording, .transcribing, .inserting: now
        case .idle, .notice, .held: needsMenuBar || (now && draft != nil)
        }
    }

    /// Mini is the lower half of its circle while nothing happens. This follows the state; nothing waits for the window.
    public var isFaceOpen: Bool { phase != .idle }

    /// The pane beside the face: words and lists for which a circle has no room.
    public var isDetailVisible: Bool {
        guard isMiniVisible else { return false }
        switch phase {
        case .preparing, .notice: return true
        // Mini shows a kept text itself.
        case .idle, .starting, .recording, .transcribing, .inserting, .held: return draft != nil || isPaneOpen || isHistoryOpen || showsUpdateNotice
        }
    }

    /// Where the pane comes from. Nil for messages, which no button opened.
    public var panelButton: PanelButton? {
        if draft != nil { return .shortcut }
        if isHistoryOpen { return .history }
        return isPaneOpen ? .engine : nil
    }

    /// Where the window of Full is now. On another Space it is away too: beside an app that fills the screen there is no menu
    /// bar with a red point. While the user edits the shortcut in it and it still has the keyboard, a look at another Space does not
    /// count; when it loses the keyboard, the edit ends as with every other app in front.
    public func fullIs(inDock: Bool, hidden: Bool, onThisSpace: Bool, hasKeyboard: Bool, covered: Bool = false) {
        isFullCovered = covered
        if fullHasKeyboard != hasKeyboard { fullHasKeyboard = hasKeyboard }
        setFullAway(inDock || hidden || !onThisSpace && !(draft != nil && hasKeyboard))
    }

    /// The editor of the shortcut is in Full, which then needs the keyboard. In Mini, also when it stands in, it is in the pane.
    public var isEditedInFull: Bool { draft != nil && isFullVisible }

    /// An edit of the shortcut ends with it: the pane of Mini would take the keyboard from the app in front.
    public func setFullAway(_ isAway: Bool) {
        let isAway = isAway && isFullOpen
        guard isAway != isFullAway else { return }
        isFullAway = isAway
        if isAway, draft != nil { cancelDraft() }
        if isAway { desk.askToEnd(.fullAway) }
    }

    /// To Mini when Full is open, and otherwise to Full, whatever the user used last.
    public func switchView() { switchView(to: isFullVisible ? .mini : .full) }

    public func switchView(to mode: ViewMode) {
        // The change to Mini ends the recording of a meeting.
        guard shownQuitQuestion == nil else { return }
        viewMode = mode
        ports.store.viewMode = mode
        isViewOpen = true
        isFullAway = false
        if mode == .mini { desk.askToEnd(.fullClosed) }
        askForFull()
    }

    /// The window comes to the front, also when it is open already.
    func askForFull() {
        guard isFullOpen else { return }
        isFullAway = false
        fullRequests += 1
    }

    /// A click on the Dock icon, wherever Full is. False when the user's view is Mini.
    @discardableResult public func bringFullBack() -> Bool {
        askForFull()
        return isFullOpen
    }

    /// Opens Full there.
    public func show(_ section: FullSection) {
        self.section = section
        switchView(to: .full)
    }

    public func choose(_ section: FullSection) { self.section = section }

    /// A dictation goes on; the menu, the shortcut and an event bring a view back.
    public func closeView() {
        // Mini only stands in for Full, which stays the user's choice.
        if isFullOpen, isFullAway {
            isPaneOpen = false
            isHistoryOpen = false
            return
        }
        desk.askToEnd(.fullClosed)
        isViewOpen = false
        isPaneOpen = false
        isHistoryOpen = false
    }

    /// The engine button of the face.
    public func toggleDetails() {
        if isPaneOpen { isPaneOpen = false } else { openDetails() }
    }

    /// The microphone belongs to a dictation, will in a moment, or is still closing after one.
    var isDictating: Bool {
        switch phase {
        case .starting, .preparing, .recording, .transcribing, .inserting: true
        case .idle, .notice, .held: isMicrophoneClosing
        }
    }

    /// Recording of any kind.
    public var isMicrophoneOpen: Bool { phase == .recording || desk.holder != nil }

    public var mainButton: MainButton {
        guard draft == nil, desk.holder == nil else { return .busy }
        return switch phase {
        case .idle, .notice, .held: .start
        case .recording: .stop
        case .starting, .preparing, .transcribing, .inserting: .busy
        }
    }

    public var canCancel: Bool {
        switch phase {
        case .starting, .preparing, .recording, .transcribing: true
        case .idle, .inserting, .notice, .held: false
        }
    }

    /// One or two words for the face; the pane has the sentence.
    public var statusWord: String {
        if let tester = desk.holder { return tester.name }
        return switch phase {
        case .idle: "Ready"
        case .starting: "Starting"
        case .preparing: "Preparing"
        case .recording: "Recording"
        case .transcribing: "Writing"
        // After a recording the app writes until macOS took the key press. The Insert button has nothing to write.
        case .inserting: isPasting ? "Pasting" : pasteRoll == nil ? "Inserting" : "Writing"
        case .notice: "Message"
        case .held: "Text kept"
        }
    }
}

/// Such as 0:07, 12:34 or 1:02:03.
public func elapsedText(_ seconds: Double) -> String {
    let whole = seconds.isFinite ? Int(min(max(seconds, 0), 360_000)) : 0
    let rest = String(format: "%02d", whole % 60)
    guard whole >= 3_600 else { return "\(whole / 60):\(rest)" }
    return "\(whole / 3_600):\(String(format: "%02d", whole / 60 % 60)):\(rest)"
}

/// Why: a place remembered on a display that is gone would put the sign of a meeting where nobody sees it.
/// What: the remembered place when one screen has the whole panel there, else the upper right corner of `main`. The
/// frames are the visible frames of the screens.
/// Test: `MeetingPanelTests`
public enum MeetingPanelPlace {
    public static func origin(remembered: CGPoint?, size: CGSize, screens: [CGRect], main: CGRect) -> CGPoint {
        if let remembered, screens.contains(where: { $0.contains(CGRect(origin: remembered, size: size)) }) { return remembered }
        return CGPoint(x: main.maxX - size.width - 16, y: main.maxY - size.height - 16)
    }
}

/// Why: a click beside the round face belongs to the app behind it, and the pane must not cover the face.
/// Test: `FacePlaceTests`
public enum FacePlace {
    public static let diameter: CGFloat = 288, gap: CGFloat = 8

    /// The window of the face. Folded it has only the lower half. It opens upwards, and on the screen.
    public static func window(isOpen: Bool, at frame: CGRect, in screen: CGRect) -> CGRect {
        guard isOpen else { return CGRect(x: frame.minX, y: frame.minY, width: diameter, height: diameter / 2) }
        return CGRect(x: max(min(frame.minX, screen.maxX - diameter), screen.minX),
                      y: max(min(frame.minY, screen.maxY - diameter), screen.minY), width: diameter, height: diameter)
    }

    /// The open face, whole in the free part of one screen: the one with the middle of its lower half, else the one that shows most
    /// of it, else `main`, the free part of the screen for a face that no screen shows. Nil when there is no screen at all.
    /// Test: `HeldFaceTests`
    public static func open(at frame: CGRect, screens: [(whole: CGRect, free: CGRect)], main: CGRect?) -> CGRect? {
        let middle = CGPoint(x: frame.midX, y: frame.minY + diameter / 4)
        func shown(on screen: CGRect) -> CGFloat {
            let part = screen.intersection(frame)
            return part.isNull ? 0 : part.width * part.height
        }
        var free = main, most: CGFloat = 0
        for screen in screens {
            if screen.whole.contains(middle) { return window(isOpen: true, at: frame, in: screen.free) }
            let part = shown(on: screen.whole)
            guard part > most else { continue }
            free = screen.free
            most = part
        }
        return free.map { window(isOpen: true, at: frame, in: $0) }
    }

    /// `size` is the square around the whole face, with y downwards.
    public static func isOnFace(_ point: CGPoint, in size: CGSize, isOpen: Bool = true) -> Bool {
        guard isOpen || point.y >= size.height / 2 else { return false }
        let radius = min(size.width, size.height) / 2
        let x = point.x - size.width / 2, y = point.y - size.height / 2
        return x * x + y * y <= radius * radius
    }

    /// Below the face or above it, or beside it when the pane is too tall for both; always inside the screen. `button` is the
    /// middle of the button it belongs to, and `isAbove` the side to try first.
    public static func pane(_ size: CGSize, at face: CGRect, in screen: CGRect, button: CGFloat? = nil,
                            isAbove: Bool = false) -> CGRect {
        let below = face.minY - gap - size.height, above = face.maxY + gap
        func fits(_ y: CGFloat) -> Bool { y >= screen.minY && y + size.height <= screen.maxY }
        var origin = CGPoint(x: (button ?? face.midX) - size.width / 2, y: isAbove ? above : below)
        if !fits(origin.y) { origin.y = isAbove ? below : above }
        if !fits(origin.y) {
            let hasRoomRight = face.maxX + gap + size.width <= screen.maxX
            origin = CGPoint(x: hasRoomRight ? face.maxX + gap : face.minX - gap - size.width, y: face.midY - size.height / 2)
        }
        origin.x = max(min(origin.x, screen.maxX - size.width), screen.minX)
        origin.y = max(min(origin.y, screen.maxY - size.height), screen.minY)
        return CGRect(origin: origin, size: size)
    }

    /// The notice of a kept text while Full is open: in the upper middle of the screen that the user works on.
    public static func notice(_ size: CGSize, in screen: CGRect) -> CGRect {
        CGRect(x: screen.midX - size.width / 2, y: max(screen.maxY - size.height - 24, screen.minY), width: size.width, height: size.height)
    }

    /// The pane slides from here to its place: a little nearer to the face, and behind it.
    public static func slideStart(_ pane: CGRect, at face: CGRect) -> CGRect {
        let way: CGFloat = 60
        if pane.minY >= face.maxY { return pane.offsetBy(dx: 0, dy: -way) }
        if pane.maxY <= face.minY { return pane.offsetBy(dx: 0, dy: way) }
        return pane.offsetBy(dx: pane.midX > face.midX ? -way : way, dy: 0)
    }
}
