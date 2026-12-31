import AppKit
import Observation

/// Why: #14910 the owner reads which build runs from the window header.
/// What: build-app.sh sets `CFBundleVersion` to the commit count of HEAD. A positive whole
/// number reads "Build 14876"; anything else, such as the test runner's "16.0", shows nothing.
/// Test: `BuildUpdateTests.testBuildNumberReadsOnlyAPositiveWholeNumber`.
enum BuildNumber {
    static func label(_ info: [String: Any]?) -> String? {
        guard let raw = info?["CFBundleVersion"] as? String,
              let number = Int(raw), number > 0 else { return nil }
        return "Build " + String(number)
    }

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

    init(appURL: URL = Bundle.main.bundleURL,
         runningID: String? = Bundle.main.object(forInfoDictionaryKey: "TrustyBuildID") as? String) {
        self.appURL = appURL.resolvingSymlinksInPath()
        self.runningID = runningID
    }

    func check() {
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
        availableID = nil
        error = nil
    }

    func relaunch() {
        check()
        guard availableID != nil, !relaunching else { return }
        let helper = Process()
        helper.executableURL = URL(fileURLWithPath: "/bin/sh")
        helper.arguments = ["-c", """
            while /bin/kill -0 "$1" 2>/dev/null; do /bin/sleep 0.1; done
            exec /usr/bin/open "$2"
            """, "trusty-relaunch", String(ProcessInfo.processInfo.processIdentifier), appURL.path]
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
