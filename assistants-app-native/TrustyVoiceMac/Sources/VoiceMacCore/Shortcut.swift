import Foundation

/// Why: the user chooses the modifiers and the key themselves.
/// What: a key code with its modifiers. `keyLabel` is the key's name on the layout it was chosen on.
/// Test: `ShortcutTests`
public struct Shortcut: Codable, Equatable, Sendable {
    public struct Modifiers: OptionSet, Codable, Sendable, Hashable {
        public let rawValue: Int
        public init(rawValue: Int) { self.rawValue = rawValue }
        public static let control = Modifiers(rawValue: 1)
        public static let option = Modifiers(rawValue: 2)
        public static let shift = Modifiers(rawValue: 4)
        public static let command = Modifiers(rawValue: 8)

        /// In the order macOS menus use.
        public static let all: [(modifier: Modifiers, symbol: String, name: String)] = [
            (.control, "⌃", "Control"), (.option, "⌥", "Option"), (.shift, "⇧", "Shift"), (.command, "⌘", "Command")
        ]
    }

    public var keyCode: UInt16
    public var keyLabel: String
    public var modifiers: Modifiers

    public init(keyCode: UInt16, keyLabel: String, modifiers: Modifiers) {
        self.keyCode = keyCode
        self.keyLabel = keyLabel
        self.modifiers = modifiers
    }

    public static let optionW = Shortcut(keyCode: 13, keyLabel: "W", modifiers: .option)
    public static let controlW = Shortcut(keyCode: 13, keyLabel: "W", modifiers: .control)
    public static let escapeKeyCode: UInt16 = 53

    public var symbols: String {
        Modifiers.all.filter { modifiers.contains($0.modifier) }.map(\.symbol).joined() + keyLabel
    }

    public var spoken: String {
        (Modifiers.all.filter { modifiers.contains($0.modifier) }.map(\.name) + [keyLabel]).joined(separator: "-")
    }

    /// Why the shortcut cannot be used, or nil. The app itself presses Command-V to insert text, so
    /// that one would start a new recording at each insertion.
    public var problem: String? {
        if modifiers.isDisjoint(with: [.control, .option, .command]) {
            return "Choose Control, Option or Command as well."
        }
        if keyCode == Self.escapeKeyCode { return "Esc is the Cancel key. Choose another key." }
        if modifiers == .command, keyLabel == "V" { return "Command-V is Paste. Choose another key." }
        return nil
    }
}

/// Why: the choice survives a relaunch.
/// Test: `aChosenShortcutIsUsedAfterARelaunch`, `savedSettingsAreReadBack`, `theEngineIsReadBack`, `theClearnessIsReadBack`, `theModeIsReadBack`
@MainActor public protocol SettingsStore: AnyObject {
    var shortcut: Shortcut { get set }
    /// The user has answered the note about Superwhisper.
    var clashNoteAnswered: Bool { get set }
    var engine: EngineID { get set }
    var viewMode: ViewMode { get set }
    /// The mode that Full shows.
    var section: FullSection { get set }
    /// How clear Mini is; nil until the user chooses.
    var clearness: Double? { get set }
    /// The highest build that the user was told about; 0 at first.
    var noticedBuild: Int { get set }
}

@MainActor public final class DefaultsStore: SettingsStore {
    private let defaults: UserDefaults
    public init(_ defaults: UserDefaults) { self.defaults = defaults }

    public var shortcut: Shortcut {
        get {
            guard let data = defaults.data(forKey: "shortcut"),
                  let saved = try? JSONDecoder().decode(Shortcut.self, from: data), saved.problem == nil else {
                return .optionW
            }
            return saved
        }
        set {
            // Two numbers and a string always encode.
            defaults.set(try? JSONEncoder().encode(newValue), forKey: "shortcut")
        }
    }

    public var clashNoteAnswered: Bool {
        get { defaults.bool(forKey: "clashNoteAnswered") }
        set { defaults.set(newValue, forKey: "clashNoteAnswered") }
    }

    /// Apple, unless the user chose an engine that this build knows.
    public var engine: EngineID {
        get { defaults.string(forKey: "engine").flatMap(EngineID.init) ?? .apple }
        set { defaults.set(newValue.rawValue, forKey: "engine") }
    }

    public var viewMode: ViewMode {
        get { defaults.string(forKey: "viewMode").flatMap(ViewMode.init) ?? .mini }
        set { defaults.set(newValue.rawValue, forKey: "viewMode") }
    }

    public var section: FullSection {
        get { FullSection.saved(defaults.string(forKey: "fullSection")) }
        set { defaults.set(newValue.rawValue, forKey: "fullSection") }
    }

    public var noticedBuild: Int {
        get { defaults.integer(forKey: "noticedBuild") }
        set { defaults.set(newValue, forKey: "noticedBuild") }
    }

    public var clearness: Double? {
        get { defaults.object(forKey: "clearness") as? Double }
        set {
            if let newValue { defaults.set(newValue, forKey: "clearness") } else { defaults.removeObject(forKey: "clearness") }
        }
    }
}
