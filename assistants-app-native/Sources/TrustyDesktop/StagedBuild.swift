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

    /// #14911: where the relaunch helper says why the app reopened without the update.
    static let resultName = "relaunch-result"

    /// Why: #14911 a quit for an update that cannot start would leave the app closed.
    /// What: nil when `launchctl print <service>` succeeds, else the reason with launchctl's
    /// own words. Asked before the app quits.
    /// Test: `BuildUpdateTests.testRelaunchNeedsTheAgentBeforeQuitting`.
    static func agentProblem(service: String, launchctl: String = "/bin/launchctl") -> String? {
        let check = Process()
        let errors = Pipe()
        check.executableURL = URL(fileURLWithPath: launchctl)
        check.arguments = ["print", service]
        check.standardInput = FileHandle.nullDevice
        check.standardOutput = FileHandle.nullDevice
        check.standardError = errors
        do { try check.run() } catch { return "The update agent can’t be checked: " + error.localizedDescription }
        let said = String(decoding: errors.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        check.waitUntilExit()
        guard check.terminationStatus != 0 else { return nil }
        let words = said.trimmingCharacters(in: .whitespacesAndNewlines)
        return "The update agent isn’t loaded, so the app stays open." + (words.isEmpty ? "" : " launchctl: " + words)
    }

    /// The helper's note from the last relaunch, read once and deleted (#14911).
    static func takeResult(state: URL) -> String? {
        let file = state.appendingPathComponent(resultName)
        guard let text = try? String(contentsOf: file, encoding: .utf8) else { return nil }
        try? FileManager.default.removeItem(at: file)
        let note = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return note.isEmpty ? nil : note
    }

    /// Why: #14911 an install the agent defers, or a kickstart that fails, must not leave the
    /// app closed for the whole wait.
    /// What: after this app quits, start the autobuild agent, which installs the staged build
    /// only through install-ta-mac-app.sh. Then open the app at its path, new or old:
    /// at once when kickstart fails, as soon as the agent's run ends with the build still staged
    /// (a deferral), when the stamp moves on, and after 900 s at most. A reopen without the
    /// update writes the reason, kickstart's own error included, to `$6`.
    /// Arguments: pid, app, service, stamp, sha, result file, launchctl, open.
    /// Test: `BuildUpdateTests.testDeferredOrFailedInstallReopensTheAppPromptly`.
    static let relaunchScript = """
        pid=$1 app=$2 service=$3 stamp=$4 sha=$5 result=$6 launchctl=$7 open=$8
        while /bin/kill -0 "$pid" 2>/dev/null; do /bin/sleep 0.1; done
        /bin/rm -f "$result"
        reopen() { if [ -n "$1" ]; then printf '%s\\n' "$1" > "$result"; fi; exec "$open" "$app"; }
        staged() { s=""; t=""; { read -r s t < "$stamp"; } 2>/dev/null; [ "$s" = "$sha" ] && [ "$t" = staged ]; }
        if ! said=$("$launchctl" kickstart "$service" 2>&1); then
          reopen "The update did not start, so this build stays staged. launchctl kickstart: $said"
        fi
        start=$(/bin/date +%s)
        while staged; do
          waited=$(( $(/bin/date +%s) - start ))
          if [ "$waited" -ge 900 ]; then reopen "The update did not finish within 15 minutes; this build stays staged."; fi
          if [ "$waited" -ge 2 ] && ! "$launchctl" print "$service" 2>/dev/null | /usr/bin/grep -q 'state = running'; then
            if staged; then reopen "The update did not run now, so this build stays staged. It installs later."; fi
          fi
          /bin/sleep 1
        done
        reopen ""
        """
}
