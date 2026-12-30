/// Why: this app cannot ask itself through Accessibility, because it would wait for its own answer. But it also counts
/// as the app in front while a panel of another app, such as Spotlight, has the keyboard.
/// What: the own way only while a window of this app has the keyboard; Accessibility in every other case.
/// Test: `theOwnWayNeedsAnOwnWindowWithTheKeyboard`
public enum FocusWay: Equatable, Sendable {
    case ownWindow, accessibility

    public static func choose(frontApp: Int32?, ownApp: Int32, hasKeyWindow: Bool) -> FocusWay {
        frontApp == ownApp && hasKeyWindow ? .ownWindow : .accessibility
    }
}
