import ApplicationServices

/// Whether a password field had the focus at the stop. A text is kept only after `noPassword`.
public enum SecureAnswer: Sendable { case password, noPassword, unknown }

/// What macOS said to one question. `absent`: the app answered that there is no such thing. A time-out, an app that ended and
/// every other error are `failed`.
public enum FocusReply: Equatable, Sendable {
    case value, absent, failed

    public init(_ error: AXError) {
        switch error {
        case .success: self = .value
        case .noValue, .attributeUnsupported: self = .absent
        default: self = .failed
        }
    }
}

/// One look at the place with the keyboard focus. `nothing`: the app in front has no such place, or it is in this app.
public enum FocusLook<Place> { case found(Place, isPassword: Bool), nothing, failed }

/// Why: the answer comes from beside the main thread, a little after the stop, and it must be about the moment of the stop.
/// What: two looks, the first soon after the stop. A late first look, a key press or click before its end, a failed look or two
/// different places are no answer.
/// Test: `PasswordCheckTests`
public enum PasswordCheck {
    /// A later look says little about the moment of the stop.
    public static let limit = Duration.milliseconds(200)

    /// `elapsed`: the time since the stop. `inputs`: the key presses and clicks since then. The one that made the stop came
    /// before it. A release and the repeats of a held key are not counted (`CGEventSource.h`).
    public static func answer<Place>(elapsed: () -> Duration, inputs: () -> Int, isSame: (Place, Place) -> Bool,
                                     look: () -> FocusLook<Place>) -> SecureAnswer {
        let first = look()
        guard elapsed() <= limit, inputs() == 0 else { return .unknown }
        switch (first, look()) {
        case (.found(let old, let wasPassword), .found(let new, let isPassword)) where isSame(old, new):
            return wasPassword || isPassword ? .password : .noPassword
        case (.nothing, .nothing): return .noPassword
        default: return .unknown
        }
    }
}
