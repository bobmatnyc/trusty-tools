import Foundation
import Security
import VoiceMacCore

/// Why: anybody can put an app into the folder for new builds, so only its signature says that it is ours.
/// What: the folder, and the two questions of `UpdateFolder` that need macOS. An ad hoc copy has no team, so its check fails.
/// The team is neither shown nor logged.
/// Test: by hand on a Mac.
enum BuildSignature {
    static let folder = URL.applicationSupportDirectory.appending(path: "io.trusty.voice.mac/Updates")

    /// Off the main thread, because a signature is checked against every file of the app. On a thread of its own, because a disk that
    /// does not answer can hold it for ever.
    static func check() async -> UpdateAnswer {
        await withCheckedContinuation { done in
            DispatchQueue.global(qos: .utility).async { done.resume(returning: look()) }
        }
    }

    private static func look() -> UpdateAnswer {
        guard let team = ownTeam(), let running = (Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String).flatMap({ Int($0) })
        else { return .failed }
        let system = ProcessInfo.processInfo.operatingSystemVersion
        return UpdateFolder(folder, running: running, system: [system.majorVersion, system.minorVersion, system.patchVersion],
                            isTrusted: { isSigned($0, by: team) }, runsHere: { hasOwnProcessor($0) }).look()
    }

    private static func ownTeam() -> String? {
        var code: SecCode?, file: SecStaticCode?, information: CFDictionary?
        guard SecCodeCopySelf([], &code) == errSecSuccess, let code,
              SecCodeCopyStaticCode(code, [], &file) == errSecSuccess, let file,
              SecCodeCopySigningInformation(file, SecCSFlags(rawValue: kSecCSSigningInformation), &information) == errSecSuccess,
              let team = (information as? [String: Any])?[kSecCodeInfoTeamIdentifier as String] as? String,
              // It becomes a part of the requirement.
              !team.isEmpty, team.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber) }) else { return nil }
        return team
    }

    private static func isSigned(_ place: URL, by team: String) -> Bool {
        let rule = "anchor apple generic and identifier \"io.trusty.voice.mac\" and certificate leaf[subject.OU] = \"\(team)\""
        var file: SecStaticCode?, requirement: SecRequirement?
        guard SecStaticCodeCreateWithPath(place as CFURL, [], &file) == errSecSuccess, let file,
              SecRequirementCreateWithString(rule as CFString, [], &requirement) == errSecSuccess, let requirement else { return false }
        let flags = SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSStrictValidate | kSecCSCheckNestedCode)
        return SecStaticCodeCheckValidity(file, flags.union(.noNetworkAccess), requirement) == errSecSuccess
    }

    private static func hasOwnProcessor(_ place: URL) -> Bool {
        #if arch(arm64)
        let own = NSBundleExecutableArchitectureARM64
        #else
        let own = NSBundleExecutableArchitectureX86_64
        #endif
        let found = CFBundleCopyExecutableArchitecturesForURL(place as CFURL) as? [Int]
        return found?.contains(own) == true
    }
}
