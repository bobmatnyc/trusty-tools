import Foundation

/// Why: #14911 scripts/ta-mac-autobuild.sh keeps a new build staged while the app runs, so the
/// app must offer the relaunch that lets it install.
/// What: reads the script's own state, never a second format. `<state>/stamp` holds
/// "<sha> <status>"; with status `staged`, the build is `<state>/staged/<sha>/Trusty Assistants.app`.
/// The state is `TA_AUTOBUILD_STATE`, else `~/.local/state/ta-mac-autobuild`, as in the script.
/// A build counts only when its Info.plist records that sha and a positive build number.
/// Test: `BuildUpdateTests.testStagedBuildOfferedOnlyWhenNewerAndValid`.
struct StagedBuild: Equatable {
    static let appName = "Trusty Assistants.app"
    static let agentLabel = "com.trusty.ta-mac-autobuild"

    let sha: String
    let number: Int
    let identifier: String?
    let app: URL

    static func defaultState(_ environment: [String: String] = ProcessInfo.processInfo.environment) -> URL {
        if let path = environment["TA_AUTOBUILD_STATE"], path.hasPrefix("/") { return URL(fileURLWithPath: path) }
        return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".local/state/ta-mac-autobuild")
    }

    static func read(state: URL) -> StagedBuild? {
        guard let text = try? String(contentsOf: state.appendingPathComponent("stamp"), encoding: .utf8) else { return nil }
        let fields = text.split(whereSeparator: \.isWhitespace).map(String.init)
        guard fields.count == 2, fields[1] == "staged", let sha = fields.first, sha.count == 40,
              sha.allSatisfy({ "0123456789abcdef".contains($0) }) else { return nil }
        let app = state.appendingPathComponent("staged/" + sha + "/" + appName)
        guard let data = try? Data(contentsOf: app.appendingPathComponent("Contents/Info.plist")),
              let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
              plist["TrustySourceCommit"] as? String == sha, let number = BuildNumber.value(plist) else { return nil }
        return StagedBuild(sha: sha, number: number, identifier: plist["CFBundleIdentifier"] as? String, app: app)
    }

    /// The same strict check install-ta-mac-app.sh runs first; the installer runs it again.
    static func signatureVerifies(_ app: URL) -> Bool {
        let check = Process()
        check.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        check.arguments = ["--verify", "--strict", "--deep", app.path]
        check.standardInput = FileHandle.nullDevice
        check.standardOutput = FileHandle.nullDevice
        check.standardError = FileHandle.nullDevice
        do { try check.run() } catch { return false }
        check.waitUntilExit()
        return check.terminationStatus == 0
    }

    /// After this app quits: start the autobuild agent, which installs the staged build only
    /// through install-ta-mac-app.sh, wait for its stamp to move on (900 s at most), then open
    /// the app at its path, new or, after a refusal, the old one.
    static let relaunchScript = """
        while /bin/kill -0 "$1" 2>/dev/null; do /bin/sleep 0.1; done
        end=$(( $(/bin/date +%s) + 900 ))
        while [ "$(/bin/date +%s)" -lt "$end" ]; do
          /bin/launchctl kickstart "$3" >/dev/null 2>&1
          /bin/sleep 20
          sha=""; status=""
          { read -r sha status < "$4"; } 2>/dev/null
          if [ "$sha" != "$5" ] || [ "$status" != staged ]; then break; fi
        done
        exec /usr/bin/open "$2"
        """
}
