import XCTest
@testable import TrustyDesktop

@MainActor
final class BuildUpdateTests: XCTestCase {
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
        let update = BuildUpdate(appURL: root, runningID: running)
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
        let relaunched = BuildUpdate(appURL: root, runningID: later)
        relaunched.check()
        XCTAssertNil(relaunched.availableID)
    }
}
