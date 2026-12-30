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
/// What: two looks, the first soon after the stop. A late first look, a failed look or two different places are no answer.
/// Test: `PasswordCheckTests`
public enum PasswordCheck {
    /// Nobody stops a recording and goes to another field in less time.
    public static let limit = Duration.milliseconds(250)

    /// `elapsed`: the time since the stop.
    public static func answer<Place>(elapsed: () -> Duration, isSame: (Place, Place) -> Bool,
                                     look: () -> FocusLook<Place>) -> SecureAnswer {
        let first = look()
        guard elapsed() <= limit else { return .unknown }
        switch (first, look()) {
        case (.found(let old, let wasPassword), .found(let new, let isPassword)) where isSame(old, new):
            return wasPassword || isPassword ? .password : .noPassword
        case (.nothing, .nothing): return .noPassword
        default: return .unknown
        }
    }
}
