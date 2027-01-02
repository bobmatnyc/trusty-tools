import AppKit
import Observation

/// Why: the window header shows which build runs. See #14910.
/// What: build-app.sh sets `CFBundleVersion` to the commit count of HEAD. A positive whole
/// number reads "Build 14876"; anything else, such as the test runner's "16.0", shows nothing.
/// Test: `BuildUpdateTests.testBuildNumberReadsOnlyAPositiveWholeNumber`.
enum BuildNumber {
    static func value(_ info: [String: Any]?) -> Int? {
        guard let raw = info?["CFBundleVersion"] as? String, let number = Int(raw), number > 0 else { return nil }
        return number
    }

    static func label(_ info: [String: Any]?) -> String? { value(info).map { "Build " + String($0) } }

    static let running = label(Bundle.main.infoDictionary)
}

@MainActor @Observable
final class BuildUpdate {
    private let appURL: URL
    private let runningID: String?
    private var deferredID: String?
    private(set) var availableID: String?
    private(set) var relaunching = false
    private(set) var error: String?
    // #14911: a build the autobuild script keeps staged while this app runs.
    private let state: URL
    private let runningNumber: Int?
    private let runningIdentifier: String?
    private let verify: (URL) -> Bool
    private var verified: [String: Bool] = [:]
    private var deferredStaged: String?
    private(set) var staged: StagedBuild?
    private var resultRead = false // #14911: the last relaunch's note is shown once

    init(appURL: URL = Bundle.main.bundleURL,
         runningID: String? = Bundle.main.object(forInfoDictionaryKey: "TrustyBuildID") as? String,
         state: URL = StagedBuild.defaultState(),
         runningNumber: Int? = BuildNumber.value(Bundle.main.infoDictionary),
         runningIdentifier: String? = Bundle.main.bundleIdentifier,
         verify: @escaping (URL) -> Bool = StagedBuild.signatureVerifies) {
        self.appURL = appURL.resolvingSymlinksInPath()
        self.runningID = runningID
        self.state = state
        self.runningNumber = runningNumber
        self.runningIdentifier = runningIdentifier
        self.verify = verify
    }

    /// Why: #14911 offer "Relaunch to update" for a staged build, never relaunch by itself.
    /// What: offered only when its build number is above the running one, its bundle id is the
    /// running one, and its signature verifies; each sha is verified once.
    /// Test: `BuildUpdateTests.testStagedBuildOfferedOnlyWhenNewerAndValid`.
    func checkStaged() {
        if !resultRead { // #14911: why the last relaunch reopened this app without the update
            resultRead = true
            error = StagedBuild.takeResult(state: state) ?? error
        }
        guard let runningNumber, let build = StagedBuild.read(state: state), build.number > runningNumber,
              build.sha != deferredStaged, build.identifier != nil, build.identifier == runningIdentifier else {
            staged = nil
            return
        }
        let valid = verified[build.sha] ?? verify(build.app)
        verified[build.sha] = valid
        staged = valid ? build : nil
    }

    func check() {
        checkStaged()
        guard let runningID else { return }
        // A Bundle caches Info.plist. Read the installed copy from disk each time.
        let url = appURL.appendingPathComponent("Contents/Info.plist")
        guard let data = try? Data(contentsOf: url),
              let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any],
              let id = plist["TrustyBuildID"] as? String, UUID(uuidString: id) != nil else { return }
        availableID = id != runningID && id != deferredID ? id : nil
    }

    func later() {
        deferredID = availableID
        deferredStaged = staged?.sha
        availableID = nil
        staged = nil
        error = nil
    }

    /// An installed newer build reopens as before; a staged one installs through the autobuild
    /// agent and install-ta-mac-app.sh after this app quits (#14911).
    func relaunch() {
        check()
        guard availableID != nil || staged != nil, !relaunching else { return }
        let pid = String(ProcessInfo.processInfo.processIdentifier)
        let helper = Process()
        helper.executableURL = URL(fileURLWithPath: "/bin/sh")
        if availableID == nil, let staged {
            let service = "gui/\(getuid())/" + StagedBuild.agentLabel
            // #14911: never quit for an update whose agent cannot start it.
            if let problem = StagedBuild.agentProblem(service: service) {
                error = problem
                return
            }
            helper.arguments = ["-c", StagedBuild.relaunchScript, "trusty-relaunch", pid, appURL.path, service,
                                state.appendingPathComponent("stamp").path, staged.sha,
                                state.appendingPathComponent(StagedBuild.resultName).path,
                                "/bin/launchctl", "/usr/bin/open"]
        } else {
            helper.arguments = ["-c", """
                while /bin/kill -0 "$1" 2>/dev/null; do /bin/sleep 0.1; done
                exec /usr/bin/open "$2"
                """, "trusty-relaunch", pid, appURL.path]
        }
        helper.standardInput = FileHandle.nullDevice
        helper.standardOutput = FileHandle.nullDevice
        helper.standardError = FileHandle.nullDevice
        do {
            try helper.run()
            relaunching = true
            NSApplication.shared.terminate(nil)
        } catch {
            self.error = "Couldn’t relaunch the app. " + error.localizedDescription
        }
    }
}
