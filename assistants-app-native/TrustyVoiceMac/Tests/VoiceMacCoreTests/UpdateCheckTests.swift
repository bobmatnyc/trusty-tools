import Foundation
import Testing
@testable import VoiceMacCore

/// Build 19 looks for a newer one. The folders are real, the signature and the processor are not.
@MainActor final class UpdateCheckTests {
    private let folder = URL.temporaryDirectory.appending(path: "update-check-\(UUID().uuidString)")

    deinit { try? FileManager.default.removeItem(at: folder) }

    private func put(_ number: String, name: String? = nil, system: String = "26.0") throws {
        let contents = folder.appending(path: "\(name ?? "build-\(number)")/Contents")
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        let list = ["CFBundleVersion": number, "LSMinimumSystemVersion": system]
        try PropertyListSerialization.data(fromPropertyList: list, format: .xml, options: 0).write(to: contents.appending(path: "Info.plist"))
    }

    /// `wrong`: the names whose signature is not ours or not valid. `foreign`: those for another processor.
    private func look(wrong: Set<String> = [], foreign: Set<String> = []) -> UpdateAnswer {
        UpdateFolder(folder, running: 19, system: [26, 1, 0], signed: { wrong.contains($0.lastPathComponent) ? nil : UpdateFolder.Description($0) },
                     runsHere: { !foreign.contains($0.lastPathComponent) }).look()
    }

    private func number(_ answer: UpdateAnswer) -> Int? {
        if case .ready(let build) = answer { build.number } else { nil }
    }

    @Test func withoutTheFolderThereIsNothingNew() { #expect(look() == .upToDate) }

    @Test func theNewestBuildIsFound() throws {
        for build in ["20", "100", "21"] { try put(build) }
        #expect(number(look()) == 100, "a number, not a word")
    }

    @Test func theSameAndOlderBuildsAreNothingNew() throws {
        for build in ["19", "18", "2"] { try put(build) }
        #expect(look() == .upToDate)
        #expect(look(wrong: ["build-18", "build-19"]) == .upToDate, "nobody needs them, so they are not checked")
    }

    @Test func aWrongSignatureIsNeverOfferedAndTheCheckSaysSo() throws {
        try put("21")
        #expect(look(wrong: ["build-21"]) == .failed)
        try put("20")
        #expect(number(look(wrong: ["build-21"])) == 20)
    }

    @Test func aBuildForAnotherMacIsNothingNew() throws {
        try put("20")
        try put("21", system: "26.2")
        try put("22", system: "27")
        #expect(look(foreign: ["build-20"]) == .upToDate)
        #expect(number(look()) == 20)
        try put("23", system: "26")
        #expect(number(look()) == 23)
    }

    @Test func aBuildWithoutAReadableDescriptionIsAFailedCheck() throws {
        try FileManager.default.createDirectory(at: folder.appending(path: "build-20/Contents"), withIntermediateDirectories: true)
        #expect(look() == .failed)
        try put("no number", name: "build-20")
        #expect(look() == .failed)
        try put("20", system: "new")
        #expect(look() == .failed)
    }

    /// It is read before the signature is known.
    @Test func aDescriptionThatIsTooLargeIsNotRead() throws {
        try put("20")
        let file = folder.appending(path: "build-20/Contents/Info.plist")
        for (size, isFound) in [(1_000, true), (UpdateFolder.Description.limit, false)] {
            let list = ["CFBundleVersion": "20", "LSMinimumSystemVersion": "26.0", "more": String(repeating: "a", count: size)]
            try PropertyListSerialization.data(fromPropertyList: list, format: .xml, options: 0).write(to: file)
            let answer = look()
            #expect(isFound ? number(answer) == 20 : answer == .failed)
        }
    }

    @Test(arguments: ["build-20/Contents/Info.plist", "build-20/Contents", "build-20"]) func aLinkIsNotFollowed(path: String) throws {
        try put("20")
        #expect(number(look()) == 20)
        let link = folder.appending(path: path), target = folder.appending(path: "elsewhere")
        try FileManager.default.moveItem(at: link, to: target)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: target)
        #expect(look() == .failed)
    }

    /// An old genuine build is put in the place of a false "build 999" between the two looks.
    @Test func aBuildThatWasExchangedMeanwhileIsNotOffered() throws {
        try put("999")
        let old = ["CFBundleVersion": "18", "LSMinimumSystemVersion": "26.0"]
        let answer = UpdateFolder(folder, running: 19, system: [26, 1, 0], signed: { _ in UpdateFolder.Description(old) }, runsHere: { _ in true }).look()
        #expect(answer == .failed)
    }

    @Test(arguments: ["build-999", "build-020", "build-+20", "build-20 copy", "build-", "20"]) func aNameWithoutItsOwnNumberIsIgnored(name: String) throws {
        try put("20", name: name)
        #expect(look() == .upToDate)
        try put("20")
        #expect(number(look()) == 20)
    }

    @Test func aCopyThatIsNotFinishedIsNotSeen() throws {
        try put("20", name: ".part-20")
        #expect(look() == .upToDate)
    }

    @Test func aFolderThatCannotBeReadIsAFailedCheck() throws {
        try Data().write(to: folder)
        #expect(look() == .failed)
    }

    @Test func theWordsSayWhatHappened() {
        let ready = UpdateAnswer.ready(ReadyBuild(number: 20, place: URL(filePath: "/tmp/New Builds/build-20")))
        #expect(ready.title == "Build 20 is ready." && ready.line.contains("/tmp/New Builds/build-20") && ready.line.contains("Nothing was installed"))
        #expect(UpdateAnswer.failed.title.contains("failed") && UpdateAnswer.upToDate.title.contains("no newer"))
    }

    @Test func noCheckDuringADictationOrATester() async {
        let rig = Rig()
        #expect(rig.app.canCheckForUpdates)
        await rig.record()
        #expect(!rig.app.canCheckForUpdates)
        await rig.optionW()
        #expect(rig.app.canCheckForUpdates)
        #expect(rig.app.desk.take(.meeting) { _ in } == true)
        #expect(!rig.app.canCheckForUpdates)
    }
}
