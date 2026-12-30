import Foundation
import Testing
@testable import MeetingTester

struct MeetingStoreTests {
    @Test(arguments: [
        ("/Applications/zoom.us.app/Contents/MacOS/zoom.us", "/Applications/zoom.us.app"),
        ("/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper",
         "/Applications/Google Chrome.app"),
        // These play the sound of any app.
        ("/System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU", nil),
        ("/usr/libexec/avconferenced", nil), ("/tmp/tool.app", nil), ("", nil)
    ] as [(String, String?)]) func aHelperBelongsToTheAppAroundIt(program: String, app: String?) {
        #expect(MeetingApp.owner(ofProgram: program) == app)
    }

    private func mode(_ url: URL) throws -> Int? {
        try FileManager.default.attributesOfItem(atPath: url.path(percentEncoded: false))[.posixPermissions] as? Int
    }

    @Test func onlyTheUserCanReadARecordingAndNoBackupHasIt() throws {
        let store = MeetingStore(root: newFolder())
        defer { try? FileManager.default.removeItem(at: store.root) }
        let directory = try store.begin(app: "zoom.us", at: .now)
        let track = MeetingStore.file(.me, in: directory)
        try WaveFile(creating: track).finish(dataBytes: 0)
        #expect(try mode(store.root) == 0o700 && mode(directory) == 0o700)
        #expect(try mode(track) == 0o600 && mode(directory.appending(path: "about.json")) == 0o600)
        for url in [store.root, directory] {
            #expect(try URL(filePath: url.path(percentEncoded: false)).resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
        }
    }

    @Test func aRecordingFromACrashIsFoundAndKept() throws {
        let store = MeetingStore(root: newFolder())
        defer { try? FileManager.default.removeItem(at: store.root) }
        let date = Date(timeIntervalSince1970: 1_000)
        let crashed = try store.begin(app: "zoom.us", at: date), empty = try store.begin(app: "zoom.us", at: date)
        #expect(crashed != empty)
        try store.update(crashed) { $0.heard = [.me] }
        for track in MeetingTrack.allCases {
            // The header still says that there is no sound, and the last sample is half there.
            try WaveFile(creating: MeetingStore.file(track, in: crashed)).append(Data(repeating: 1, count: 64_001))
            _ = try WaveFile(creating: MeetingStore.file(track, in: empty))
        }
        let result = store.recover()
        #expect(result.found == 1 && result.error == nil)
        let list = try store.list(), found = try #require(list.first { $0.id == crashed.lastPathComponent })
        #expect(list.count == 2, "an empty one stays until the user deletes it")
        #expect(found.end == .interrupted && found.app == "zoom.us" && found.seconds == 2 && found.date == date)
        #expect(found.missing == [.others])
        let header = try Data(contentsOf: MeetingStore.file(.me, in: crashed)).prefix(WaveFile.headerBytes)
        #expect(header == WaveFile.header(dataBytes: 64_000))
        #expect(store.recover().found == 0, "only once")
    }

    @Test func aSilentTrackIsNoticed() {
        func all(_ seconds: Double, _ heard: [MeetingTrack: Double], plays: Bool = true) -> [TrackWarning] {
            TrackWarning.all(seconds: seconds, lastHeard: heard, appPlays: plays)
        }
        #expect(all(4, [:]).isEmpty)
        #expect(all(5, [:]) == [.microphoneSilent, .othersSilent])
        #expect(all(5, [.me: 5], plays: false) == [.appNotPlaying])
        #expect(all(60, [.me: 59, .others: 10]).isEmpty, "the others may be silent for a while")
        #expect(all(130, [.me: 121, .others: 10]) == [.othersQuiet])
        // The call moved to another app, and this one stays open.
        #expect(all(30, [.me: 29, .others: 10], plays: false) == [.appNotPlaying])
        #expect(TrackWarning.all(seconds: 30, lastHeard: [.me: 29, .others: 20], appPlays: true, missing: 9).isEmpty)
        #expect(TrackWarning.all(seconds: 30, lastHeard: [.me: 29, .others: 20], appPlays: true, missing: 10) == [.othersMissing])
        #expect(all(130, [.me: 120, .others: 129]) == [.microphoneSilent])
        #expect(TrackWarning.all(seconds: 60, lastHeard: [.me: 59], appPlays: false, hasOthers: false).isEmpty, "in person")
    }

    @Test func everyEndSaysWhy() {
        for end in MeetingEnd.allCases where end != .stopped {
            #expect(end.line?.isEmpty == false)
            #expect(MeetingMessage.saved(end, missing: []).line.hasPrefix(end.line ?? "?"))
            #expect(MeetingMessage.notClosed(end).line.hasPrefix(end.line ?? "?"))
        }
        #expect(!MeetingMessage.notClosed(.stopped).line.contains("is saved"))
        #expect(MeetingMessage.saved(.stopped, missing: []).line == "The recording is saved.")
        #expect(MeetingMessage.saved(.stopped, missing: [.others]).line.contains("The others were not heard"))
    }
}
