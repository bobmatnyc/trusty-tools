import Foundation

// #14807: what the linked files of the iPhone apps and Trusty Assistants expect, in the form of this app.

/// Why: on a Mac this app and Trusty Assistants share the login keychain, so a shared default name would be one item.
/// What: replaces LocalIdentifiers.swift, whose name comes from the Info.plist and falls back to the one of Trusty
/// Assistants. Here the name is fixed.
/// Test: `thePairingHasAKeychainNameOfThisApp`
enum LocalIdentifiers {
    static func service(_ name: String) -> String { "io.trusty.voice.mac." + name }
}

/// As in Services.swift of the iPhone app, which brings its dictation along.
protocol ReplyFailure: Error {
    var wasSent: Bool { get }
    var endsListening: Bool { get }
    var refusal: String? { get }
}

/// As in BackgroundTime.swift of the iPhone app, which needs UIKit.
@MainActor protocol BackgroundTime: AnyObject {
    func begin(expired: @escaping @MainActor () -> Void)
    func end()
}

/// macOS does not suspend an app that leaves the screen, so there is nothing to ask for.
@MainActor final class AppBackgroundTime: BackgroundTime {
    func begin(expired: @escaping @MainActor () -> Void) {}
    func end() {}
}
