import Foundation

/// Why: apps with web content show their text fields to other programs only when asked, each kind in its
/// own way, and some of them only after a wait.
/// What: which switch to use for which app, when, and how long to look for the field afterwards.
/// Read in Chromium 159 (`chrome_browser_application_mac.mm`): the app class `BrowserCrApplication`
/// knows only `AXEnhancedUserInterface`, which works two seconds after the last request. Reading the
/// app's role switches the web content on at once and changes nothing else.
/// Test: `FieldRevealTests`, `OwnWindowTests`, `aFieldThatAppearsAfterTwoSecondsIsFound`
public enum AppKind: Equatable, Sendable {
    /// Chrome and apps built on Chrome's own classes, such as Codex.
    case chromium
    case electron
    /// This app. It knows its own fields at once and must not ask itself.
    case own
    case other

    private static let chromiumNames = ["com.google.Chrome", "com.microsoft.edgemac", "com.brave.Browser",
                                        "org.chromium.Chromium", "com.vivaldi.Vivaldi", "company.thebrowser."]

    /// `principalClass` is `NSPrincipalClass` of the app's Info.plist. It decides, not the bundle
    /// identifier, so that an app built the same way needs no entry in a list.
    public init(principalClass: String?, bundleIdentifier: String?) {
        if principalClass == "BrowserCrApplication"
            || Self.chromiumNames.contains(where: { bundleIdentifier?.hasPrefix($0) == true }) {
            self = .chromium
        } else if ["AtomApplication", "ElectronApplication"].contains(principalClass) {
            self = .electron
        } else {
            self = .other
        }
    }

    /// One look takes 50 ms. Chromium's two seconds begin at `heavySwitchLook`.
    public static let heavySwitchLook = 12

    /// What to do before look number `look`. The heavy switch can disturb how other programs move the
    /// app's windows, so it comes only when the light one showed no field, and only where it is needed.
    public func switches(before look: Int) -> [FieldSwitch] {
        switch (self, look) {
        case (.own, _): []
        case (.chromium, 0): [.manual, .readRole]
        case (.chromium, Self.heavySwitchLook): [.enhanced]
        case (_, 0): [.manual]
        default: []
        }
    }

    public var looks: Int {
        switch self {
        case .chromium, .electron: 80
        case .own, .other: 20
        }
    }
}

public enum FieldSwitch: Sendable {
    /// `AXManualAccessibility`, made by Electron for this purpose. Other apps ignore it.
    case manual
    /// Reads the role of the app itself.
    case readRole
    /// `AXEnhancedUserInterface`
    case enhanced
}

/// Why: the user can tell what happened without any of their text.
/// What: why no field was found. The role is a fixed name of macOS, such as `AXGroup`.
/// Test: `thePaneSaysWhyNoFieldWasFound`
public enum MissingField: Equatable, Sendable {
    case noElement
    case notEditable(role: String?)
    /// It appeared after the search ended.
    case tooLate
    /// It appeared late and after a click or a key, so it may be another field than at the start.
    case lateAfterInput
    case otherApp

    /// For the log, without the role, which comes from the app in front.
    var cause: NoFieldCause {
        switch self {
        case .noElement: .noElement
        case .notEditable: .notEditable
        case .tooLate: .tooLate
        case .lateAfterInput: .lateAfterInput
        case .otherApp: .otherApp
        }
    }

    public var line: String {
        switch self {
        case .noElement: "Detail: the app named no focused element."
        case .notEditable(let role): "Detail: the focused element is not a text field (\(Self.safe(role)))."
        case .tooLate: "Detail: the app showed its text field too late. Dictate again; it should work now."
        case .lateAfterInput: "Detail: the app showed its text field only after you clicked or typed. Dictate again."
        case .otherApp: "Detail: another app came to the front."
        }
    }

    /// An app could put any text there; only names like those of macOS are shown.
    private static func safe(_ role: String?) -> String {
        guard let role, role.hasPrefix("AX"), role.count <= 32,
              role.allSatisfy({ $0.isASCII && $0.isLetter }) else { return "unknown role" }
        return role
    }
}

/// `MissingField` as names only. `noLongerEditable`: the field of the start was found, but takes no text now.
public enum NoFieldCause: Sendable { case noElement, notEditable, tooLate, lateAfterInput, otherApp, noLongerEditable }
