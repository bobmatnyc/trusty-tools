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
                            signed: { description(of: $0, by: team) }, runsHere: { hasOwnProcessor($0) }).look()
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

    /// The check and the description come from one code object: macOS gives the Info.plist only when it has the sum in the
    /// signature that this object holds.
    private static func description(of place: URL, by team: String) -> UpdateFolder.Description? {
        let rule = "anchor apple generic and identifier \"io.trusty.voice.mac\" and certificate leaf[subject.OU] = \"\(team)\""
        var file: SecStaticCode?, requirement: SecRequirement?, information: CFDictionary?
        guard SecStaticCodeCreateWithPath(place as CFURL, [], &file) == errSecSuccess, let file,
              SecRequirementCreateWithString(rule as CFString, [], &requirement) == errSecSuccess, let requirement else { return nil }
        let flags = SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSStrictValidate | kSecCSCheckNestedCode)
        guard SecStaticCodeCheckValidity(file, flags.union(.noNetworkAccess), requirement) == errSecSuccess,
              SecCodeCopySigningInformation(file, SecCSFlags(rawValue: kSecCSSigningInformation), &information) == errSecSuccess,
              let list = (information as? [String: Any])?[kSecCodeInfoPList as String] as? [String: Any] else { return nil }
        return UpdateFolder.Description(list)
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
