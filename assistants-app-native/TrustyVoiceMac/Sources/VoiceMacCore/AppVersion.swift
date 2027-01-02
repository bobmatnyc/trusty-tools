import Foundation

/// Why: the user must see which build runs, and a wrong number is worse than none.
/// What: version and build of the running app, read here only. What is missing or empty is left out.
/// Test: `AppVersionTests`
public struct AppVersion: Equatable, Sendable {
    public static let running = AppVersion(number: listed("CFBundleShortVersionString"), build: listed("CFBundleVersion"))

    public let number, build: String?

    public init(number: String?, build: String?) {
        self.number = number?.isEmpty == false ? number : nil
        self.build = build?.isEmpty == false ? build : nil
    }

    private static func listed(_ key: String) -> String? { Bundle.main.object(forInfoDictionaryKey: key) as? String }

    /// On Mini, such as "0.1 (18)".
    public var short: String? {
        guard let build else { return number }
        return number.map { "\($0) (\(build))" } ?? "(\(build))"
    }

    /// For VoiceOver, such as "Version 0.1, build 18".
    public var spoken: String? {
        guard let build else { return number.map { "Version \($0)" } }
        return number.map { "Version \($0), build \(build)" } ?? "Build \(build)"
    }

    /// In the menu and the alerts, after the word "version".
    public var line: String { [number, build].compactMap { $0 }.joined(separator: ", build ") }
}
