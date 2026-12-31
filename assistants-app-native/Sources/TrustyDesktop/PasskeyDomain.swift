import Foundation

/// Why: the passkey relying-party id belongs to one installation, so the
/// source carries none; an app built without one must offer no passkey.
/// What: reads the `TAPasskeyDomain` Info.plist key. The `TA_PASSKEY_DOMAIN`
/// build setting fills it from Config/Shared.xcconfig (empty) and the untracked
/// Config/Local.xcconfig; NativeSession/build-app.sh fills it for the Mac app.
/// The same setting fills the `webcredentials:` entitlement. An absent, empty,
/// unexpanded or malformed value yields nil: passkeys are off (fail closed).
/// Test: `PasskeyDomainTests`.
enum PasskeyDomain {
    static let infoKey = "TAPasskeyDomain"

    /// The relying-party id, or nil when passkeys are off.
    static func relyingParty(info: [String: Any]? = Bundle.main.infoDictionary) -> String? {
        guard let value = info?[infoKey] as? String, isHostName(value) else { return nil }
        return value
    }

    /// The Associated Domains entry this build carries, or nil when passkeys are off.
    static func webCredentials(info: [String: Any]? = Bundle.main.infoDictionary) -> String? {
        relyingParty(info: info).map { "webcredentials:" + $0 }
    }

    /// A bare lower-case host name of two or more labels; the rule
    /// NativeSession/local_ids.py `HOST` applies at build time.
    static func isHostName(_ value: String) -> Bool {
        let labels = value.split(separator: ".", omittingEmptySubsequences: false)
        guard value.utf8.count <= 253, labels.count >= 2, let top = labels.last,
              top.count >= 2, top.allSatisfy({ $0.isASCII && $0.isLowercase }) else { return false }
        return labels.allSatisfy { label in
            (1...63).contains(label.count) && label.first != "-" && label.last != "-"
                && label.allSatisfy { $0.isASCII && ($0.isLowercase || $0.isNumber || $0 == "-") }
        }
    }
}
