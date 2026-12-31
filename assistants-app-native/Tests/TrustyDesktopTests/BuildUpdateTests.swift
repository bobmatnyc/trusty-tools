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
