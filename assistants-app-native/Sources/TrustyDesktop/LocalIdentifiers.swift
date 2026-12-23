import Foundation

/// Why: reverse-domain identifiers belong to one installation, so the source
/// carries only a neutral default. An installed app keeps its Keychain items
/// when its local config sets the prefixes it was built with (#13125).
/// What: reads the `TAAppIDPrefix` and `TAServiceIDPrefix` Info.plist keys. The
/// `TA_APP_ID_PREFIX` and `TA_SERVICE_ID_PREFIX` build settings fill them from
/// Config/Shared.xcconfig and the untracked Config/Local.xcconfig;
/// NativeSession/build-app.sh fills them for the Mac app. An absent or
/// unexpanded key yields `neutralPrefix`, the Shared.xcconfig value.
/// Test: `LocalIdentifiersTests`.
enum LocalIdentifiers {
    static let neutralPrefix = "io.trusty.assistants"

    static func prefix(_ key: String, info: [String: Any]? = Bundle.main.infoDictionary) -> String {
        guard let value = info?[key] as? String, !value.isEmpty, !value.contains("$(") else { return neutralPrefix }
        return value
    }

    /// An app-scoped identifier, such as the private attachment type.
    static func app(_ name: String, info: [String: Any]? = Bundle.main.infoDictionary) -> String {
        prefix("TAAppIDPrefix", info: info) + "." + name
    }

    /// A service-scoped identifier, such as a Keychain service or queue label.
    static func service(_ name: String, info: [String: Any]? = Bundle.main.infoDictionary) -> String {
        prefix("TAServiceIDPrefix", info: info) + "." + name
    }
}
