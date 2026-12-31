import XCTest
@testable import TrustyDesktop

@MainActor
final class BuildUpdateTests: XCTestCase {
    /// #14911: the state that scripts/ta-mac-autobuild.sh writes, read the same way.
    private static let sha = String(repeating: "a1", count: 20)
    private static func stage(_ state: URL, stamp: String, commit: String = sha, number: String = "120",
                              identifier: String = "com.example.native") throws {
        let contents = state.appendingPathComponent("staged/" + sha + "/" + StagedBuild.appName + "/Contents")
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        let plist: [String: Any] = ["TrustySourceCommit": commit, "CFBundleVersion": number,
                                    "CFBundleIdentifier": identifier, "TrustyBuildID": UUID().uuidString]
        try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            .write(to: contents.appendingPathComponent("Info.plist"))
        try Data(stamp.utf8).write(to: state.appendingPathComponent("stamp"))
    }

    func testStagedBuildOfferedOnlyWhenNewerAndValid() throws {
        let state = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: state, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: state) }
        var verifies = true
        var checks = 0
        let update = BuildUpdate(appURL: state, runningID: nil, state: state, runningNumber: 110,
                                 runningIdentifier: "com.example.native") { _ in checks += 1; return verifies }
        update.check()
        XCTAssertNil(update.staged, "no staged build")
        for number in ["100", "110"] {
            try Self.stage(state, stamp: Self.sha + " staged\n", number: number)
            update.check()
            XCTAssertNil(update.staged, "a staged build \(number) is not newer than 110")
        }
        try Self.stage(state, stamp: Self.sha + " staged\n", number: "120")
        update.check()
        XCTAssertEqual(update.staged?.sha, Self.sha, "a newer staged build is offered")
        XCTAssertEqual(update.staged?.number, 120)
        XCTAssertNil(update.availableID)
        update.check()
        XCTAssertEqual(checks, 1, "each staged sha is verified once")
        update.later()
        update.check()
        XCTAssertNil(update.staged, "Later holds for this build")

        let fresh = { BuildUpdate(appURL: state, runningID: nil, state: state, runningNumber: 110,
                                  runningIdentifier: "com.example.native") { _ in verifies } }
        verifies = false
        var other = fresh()
        other.check()
        XCTAssertNil(other.staged, "a build whose signature fails is not offered")
        verifies = true
        for (stamp, commit, identifier, why) in [
            (Self.sha + " installed\n", Self.sha, "com.example.native", "not staged"),
            (Self.sha + " staged\n", String(repeating: "b2", count: 20), "com.example.native", "another commit"),
            (Self.sha + " staged\n", Self.sha, "com.trusty.trusty-assistants.gui", "another app"),
            ("short staged\n", Self.sha, "com.example.native", "not a sha")] {
            try Self.stage(state, stamp: stamp, commit: commit, identifier: identifier)
            other = fresh()
            other.check()
            XCTAssertNil(other.staged, why)
        }
        try Self.stage(state, stamp: Self.sha + " staged\n")
        other = fresh()
        other.check()
        XCTAssertNotNil(other.staged, "the same build, valid again, is offered")
    }

    /// #14911: a fake launchctl and open. `opened` receives the path open was given.
    private static func tools(_ folder: URL, kickstart: String, print: String) throws
        -> (launchctl: String, open: String, opened: URL) {
        let opened = folder.appendingPathComponent("opened")
        let launchctl = folder.appendingPathComponent("launchctl"), open = folder.appendingPathComponent("open")
        try Data("#!/bin/sh\ncase \"$1\" in kickstart) \(kickstart) ;; print) \(print) ;; esac\n".utf8).write(to: launchctl)
        try Data("#!/bin/sh\nprintf '%s' \"$1\" > '\(opened.path)'\n".utf8).write(to: open)
        for tool in [launchctl, open] {
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: tool.path)
        }
        return (launchctl.path, open.path, opened)
    }

    /// Runs the relaunch helper as BuildUpdate does, for an app that has quit; returns the seconds
    /// it took. A helper still waiting after 30 s is ended, and the caller's checks fail.
    private static func relaunch(_ state: URL, _ tools: (launchctl: String, open: String, opened: URL)) throws -> TimeInterval {
        let quit = Process()
        quit.executableURL = URL(fileURLWithPath: "/usr/bin/true")
        try quit.run()
        quit.waitUntilExit()
        let helper = Process()
        helper.executableURL = URL(fileURLWithPath: "/bin/sh")
        helper.arguments = ["-c", StagedBuild.relaunchScript, "trusty-relaunch", String(quit.processIdentifier),
                            "/Applications/Example.app", "gui/501/" + StagedBuild.agentLabel,
                            state.appendingPathComponent("stamp").path, sha,
                            state.appendingPathComponent(StagedBuild.resultName).path, tools.launchctl, tools.open]
        let began = Date()
        try helper.run()
        while helper.isRunning, Date().timeIntervalSince(began) < 30 { Thread.sleep(forTimeInterval: 0.1) }
        if helper.isRunning { helper.terminate() }
        return Date().timeIntervalSince(began)
    }

    /// #14911: the app never stays closed while an install cannot go ahead, and says why.
    func testDeferredOrFailedInstallReopensTheAppPromptly() throws {
        let state = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: state, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: state) }
        let result = state.appendingPathComponent(StagedBuild.resultName)
        func note() -> String { (try? String(contentsOf: result, encoding: .utf8)) ?? "" }

        // The agent runs and ends, and the build is still staged: the install was deferred.
        try Self.stage(state, stamp: Self.sha + " staged\n")
        var fake = try Self.tools(state, kickstart: "exit 0", print: "echo 'state = not running'")
        XCTAssertLessThan(try Self.relaunch(state, fake), 15, "a deferral reopens the app at once")
        XCTAssertEqual(try String(contentsOf: fake.opened, encoding: .utf8), "/Applications/Example.app")
        XCTAssertTrue(note().contains("did not run now"), note())
        let update = BuildUpdate(appURL: state, runningID: nil, state: state, runningNumber: 110,
                                 runningIdentifier: "com.example.native") { _ in true }
        update.check()
        XCTAssertEqual(update.error, "The update did not run now, so this build stays staged. It installs later.")
        XCTAssertNotNil(update.staged, "the build is offered again")
        XCTAssertFalse(FileManager.default.fileExists(atPath: result.path), "the note is shown once")

        // kickstart fails: the app opens at once, and launchctl's words are kept.
        try FileManager.default.removeItem(at: fake.opened)
        fake = try Self.tools(state, kickstart: "echo 'Could not find service' >&2; exit 113", print: "exit 113")
        XCTAssertLessThan(try Self.relaunch(state, fake), 5)
        XCTAssertTrue(FileManager.default.fileExists(atPath: fake.opened.path), "the app reopens")
        XCTAssertTrue(note().contains("launchctl kickstart: Could not find service"), note())

        // The install runs and the stamp moves on: the app opens with no note.
        try FileManager.default.removeItem(at: fake.opened)
        let stamp = state.appendingPathComponent("stamp").path
        fake = try Self.tools(state, kickstart: "printf '%s installed' \(Self.sha) > '\(stamp)'", print: "echo 'state = running'")
        XCTAssertLessThan(try Self.relaunch(state, fake), 15)
        XCTAssertTrue(FileManager.default.fileExists(atPath: fake.opened.path), "the app reopens")
        XCTAssertFalse(FileManager.default.fileExists(atPath: result.path), "an install leaves no note")
    }

    /// #14911: with the agent not loaded the app does not quit; launchctl's words are shown.
    func testRelaunchNeedsTheAgentBeforeQuitting() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        var fake = try Self.tools(folder, kickstart: "exit 0", print: "exit 0")
        XCTAssertNil(StagedBuild.agentProblem(service: "gui/501/example", launchctl: fake.launchctl))
        fake = try Self.tools(folder, kickstart: "exit 0", print: "echo 'Could not find service' >&2; exit 113")
        let problem = StagedBuild.agentProblem(service: "gui/501/example", launchctl: fake.launchctl)
        XCTAssertEqual(problem, "The update agent isn’t loaded, so the app stays open. launchctl: Could not find service")
    }

    func testStagedStateFollowsTheScriptDefault() {
        XCTAssertEqual(StagedBuild.defaultState(["TA_AUTOBUILD_STATE": "/tmp/ab"]).path, "/tmp/ab")
        XCTAssertTrue(StagedBuild.defaultState([:]).path.hasSuffix("/.local/state/ta-mac-autobuild"))
        XCTAssertTrue(StagedBuild.defaultState(["TA_AUTOBUILD_STATE": "relative"]).path.hasSuffix("/.local/state/ta-mac-autobuild"))
    }

    /// #14910: build-app.sh writes the commit count; the header shows it and nothing else.
    func testBuildNumberReadsOnlyAPositiveWholeNumber() {
        XCTAssertEqual(BuildNumber.label(["CFBundleVersion": "14876"]), "Build 14876")
        XCTAssertEqual(BuildNumber.label(["CFBundleVersion": "1"]), "Build 1")
        for value: Any in ["", "0", "-3", "1.2", "16.0", " 12", "12a", "١٢", 12] {
            XCTAssertNil(BuildNumber.label(["CFBundleVersion": value]), "\(value)")
        }
        XCTAssertNil(BuildNumber.label(nil))
        XCTAssertNil(BuildNumber.label([:]))
    }

    func testOffersOnlyPublishedBuildsAndRemembersLaterForOneBuild() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let contents = root.appendingPathComponent("Contents")
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let plist = contents.appendingPathComponent("Info.plist")
        func publish(_ id: String) throws {
            let data = try PropertyListSerialization.data(fromPropertyList: ["TrustyBuildID": id], format: .xml, options: 0)
            try data.write(to: plist, options: .atomic)
        }
        let running = UUID().uuidString, next = UUID().uuidString, later = UUID().uuidString
        let update = BuildUpdate(appURL: root, runningID: running, state: root.appendingPathComponent("state"),
                                 runningNumber: 1, runningIdentifier: "id", verify: { _ in true })
        update.check()
        XCTAssertNil(update.availableID)
        try publish(running)
        update.check()
        XCTAssertNil(update.availableID)
        try publish("incomplete")
        update.check()
        XCTAssertNil(update.availableID)
        try publish(next)
        update.check()
        XCTAssertEqual(update.availableID, next)
        update.later()
        update.check()
        XCTAssertNil(update.availableID)
        try publish(later)
        update.check()
        XCTAssertEqual(update.availableID, later)
        let relaunched = BuildUpdate(appURL: root, runningID: later, state: root.appendingPathComponent("state"),
                                     runningNumber: 1, runningIdentifier: "id", verify: { _ in true })
        relaunched.check()
        XCTAssertNil(relaunched.availableID)
    }
}
