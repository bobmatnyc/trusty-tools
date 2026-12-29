import Foundation
import Testing
@testable import FileTranscript
@testable import MeetingTester

private func made(_ text: String) -> FileTranscript {
    FileTranscript(you: [TimedWord(text: text, start: 0, end: 1)], others: [], segments: [])
}

private func names(in directory: URL) -> Set<String> {
    Set((try? FileManager.default.contentsOfDirectory(atPath: directory.path(percentEncoded: false))) ?? [])
}

struct MeetingTextFileTests {
    private func recording() throws -> (store: MeetingStore, directory: URL, id: String) {
        let store = MeetingStore(root: newFolder())
        let directory = try store.begin(app: "zoom.us", at: .now)
        return (store, directory, directory.lastPathComponent)
    }

    @Test func theTextLiesWithItsSoundForThisUserOnly() throws {
        let (store, directory, id) = try recording()
        defer { try? FileManager.default.removeItem(at: store.root) }
        #expect(!store.hasText(id) && store.text(of: id) == nil)
        try store.save(made("One"), of: id)
        try store.save(made("Two"), of: id)
        #expect(store.hasText(id) && store.text(of: id) == made("Two"))
        #expect(names(in: directory) == ["about.json", "transcript.json"], "no other copy")
        let file = directory.appending(path: "transcript.json").path(percentEncoded: false)
        let rights = try FileManager.default.attributesOfItem(atPath: file)[.posixPermissions] as? Int
        #expect(rights == 0o600)
    }

    @Test func aFailedSaveLeavesTheTextFromBefore() throws {
        let (store, directory, id) = try recording()
        let path = directory.path(percentEncoded: false)
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: path)
            try? FileManager.default.removeItem(at: store.root)
        }
        try store.save(made("One"), of: id)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: path)
        #expect(throws: (any Error).self) { try store.save(made("Two"), of: id) }
        #expect(store.text(of: id) == made("One"))
    }

    /// The last step cannot be done, because a folder is in the way.
    @Test func aSaveThatStopsAtItsLastStepLeavesNothingBehind() throws {
        let (store, directory, id) = try recording()
        defer { try? FileManager.default.removeItem(at: store.root) }
        try FileManager.default.createDirectory(at: directory.appending(path: "transcript.json/in the way"), withIntermediateDirectories: true)
        #expect(throws: (any Error).self) { try store.save(made("One"), of: id) }
        #expect(names(in: directory) == ["about.json", "transcript.json"])
        #expect(store.text(of: id) == nil)
    }

    @Test func halfATextFromACrashNeverCountsAndGoes() throws {
        let (store, directory, id) = try recording()
        defer { try? FileManager.default.removeItem(at: store.root) }
        let half = directory.appending(path: "transcript-new.json")
        try made("One").saved().write(to: half)
        #expect(!store.hasText(id) && store.text(of: id) == nil)
        try store.update(directory) { $0.end = .stopped }
        _ = store.recover()
        #expect(names(in: directory) == ["about.json"])
    }

    @Test func aTextNeverComesBackAfterItsRecordingWasDeleted() throws {
        let (store, directory, id) = try recording()
        defer { try? FileManager.default.removeItem(at: store.root) }
        try store.save(made("One"), of: id)
        try store.delete(directory)
        #expect(throws: (any Error).self) { try store.save(made("One"), of: id) }
        #expect(names(in: store.root).isEmpty)
    }
}

@MainActor struct MeetingSavedTextTests {
    private func rig() -> Rig { Rig(words: [GivenWord(text: "Hello", start: 0, end: 1)]) }

    /// Runs what the model asked for; the rig only writes it down.
    private func finishText(_ rig: Rig) async throws {
        let tracks = try #require(rig.texts.last)
        // Without the other track there is no speaker step, which needs a real model.
        rig.recorder.text.openMeeting(MeetingTracks(you: tracks.you, others: nil))
        await rig.wait { isDone(rig.recorder) }
        #expect(isDone(rig.recorder))
    }

    private func isDone(_ recorder: MeetingTesterModel) -> Bool {
        if case .done = recorder.text.state { true } else { false }
    }

    /// Another start of the app with the same recordings.
    private func restarted(_ rig: Rig) async -> MeetingTesterModel {
        let none = newFolder()
        let text = FileTranscriptModel(checkIn: none, models: none, checksums: none, locale: .current, given: [])
        let ports = MeetingPorts(capture: FakeCapture(), player: FakePlayer(), microphoneIsAllowed: { true }, freeBytes: { nil }, now: { 0 },
                                 makeText: { _ in }, closeText: { _ in }, pause: { _ in })
        let recorder = MeetingTesterModel(desk: MicrophoneDesk(), ports: ports, store: rig.store, text: text)
        await recorder.settle()
        return recorder
    }

    @Test func theTextIsSavedOnlyWhenItIsComplete() async throws {
        let rig = rig()
        await rig.recordOne()
        let meeting = try #require(rig.recorder.meetings.first)
        #expect(!rig.recorder.isTextSaved && rig.recorder.withText.isEmpty)
        #expect(!names(in: meeting.directory).contains("transcript.json"))
        try await finishText(rig)
        #expect(rig.recorder.isTextSaved && rig.recorder.withText == [meeting.id])
        let saved = try #require(rig.store.text(of: meeting.id))
        #expect(rig.recorder.text.state == .done(saved))
    }

    @Test func afterARestartTheSavedTextIsShown() async throws {
        let rig = rig()
        await rig.recordOne()
        try await finishText(rig)
        let later = await restarted(rig)
        let meeting = try #require(later.meetings.first)
        #expect(later.withText == [meeting.id] && later.textOf == nil)
        later.showText(meeting)
        #expect(later.text.state == rig.recorder.text.state && isDone(later))
        #expect(later.isTextShown && later.isTextSaved && later.textOf == meeting.id)
    }

    @Test func aDamagedTextIsNoTextAndTheRecordingStays() async throws {
        let rig = rig()
        await rig.recordOne()
        try await finishText(rig)
        let meeting = try #require(rig.recorder.meetings.first)
        let sound = try meeting.tracks.map { try Data(contentsOf: $0) }
        let file = meeting.directory.appending(path: "transcript.json")
        try Data(contentsOf: file).dropLast(5).write(to: file)
        let later = await restarted(rig)
        later.showText(meeting)
        #expect(later.message == .textUnreadable && !later.isTextShown && later.text.state == .empty)
        #expect(later.withText.isEmpty, "the row offers Make Text again")
        later.makeText(meeting)
        #expect(later.isTextShown && later.textOf == meeting.id && later.message == nil)
        let soundAfter = try meeting.tracks.map { try Data(contentsOf: $0) }
        #expect(soundAfter == sound)
    }

    @Test func aFailedSaveIsSaidAndTheTextStays() async throws {
        let rig = rig()
        await rig.recordOne()
        let meeting = try #require(rig.recorder.meetings.first), path = meeting.directory.path(percentEncoded: false)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: path)
        try await finishText(rig)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: path)
        #expect(rig.recorder.message == .textNotSaved)
        #expect(!rig.recorder.isTextSaved && rig.recorder.withText.isEmpty && rig.recorder.isTextShown)
    }

    @Test func anOldTextStaysUntilTheNewOneIsComplete() async throws {
        let rig = rig()
        await rig.recordOne()
        try await finishText(rig)
        let meeting = try #require(rig.recorder.meetings.first), old = try #require(rig.store.text(of: meeting.id))
        rig.recorder.makeText(meeting)
        #expect(rig.store.text(of: meeting.id) == old && !rig.recorder.isTextSaved)
        // The new run ends without a text.
        rig.recorder.text.close()
        rig.recorder.showText(meeting)
        #expect(rig.recorder.text.state == .done(old) && rig.recorder.isTextSaved)
    }

    @Test func nothingStopsATextThatIsBeingMade() async throws {
        let rig = rig()
        await rig.recordOne()
        let first = try #require(rig.recorder.meetings.first)
        // The word step waits until the dictation ends.
        rig.recorder.text.dictation(usesApple: true)
        rig.recorder.text.openMeeting(MeetingTracks(you: rig.texts.last?.you, others: nil))
        await rig.wait { rig.recorder.text.state == .working(.waiting) }
        await rig.recordOne()
        let second = try #require(rig.recorder.meetings.first { $0.id != first.id })
        #expect(rig.texts.count == 1 && rig.recorder.textOf == first.id, "the end of a recording")
        #expect(rig.recorder.textNotStarted == [second.id])
        rig.recorder.makeText(second)
        #expect(rig.texts.count == 1 && rig.recorder.textOf == first.id, "Make Text")
        try rig.store.save(made("Second"), of: second.id)
        await rig.recorder.reload()
        rig.recorder.showText(second)
        #expect(rig.recorder.text.state == .working(.waiting) && rig.recorder.textOf == first.id, "Show Text")
        #expect(rig.recorder.isMakingText(ofAnotherThan: second) && !rig.recorder.isMakingText(ofAnotherThan: first))
        rig.recorder.text.dictation(usesApple: false)
        await rig.wait { isDone(rig.recorder) }
        #expect(rig.recorder.withText == [first.id, second.id])
        rig.recorder.showText(second)
        #expect(rig.recorder.text.state == .done(made("Second")) && rig.recorder.textNotStarted.isEmpty)
    }

    @Test func deleteTakesTheTextToo() async throws {
        let rig = rig()
        await rig.recordOne()
        try await finishText(rig)
        let meeting = try #require(rig.recorder.meetings.first)
        await rig.recorder.delete(meeting)
        #expect(rig.folders.isEmpty && rig.recorder.meetings.isEmpty && rig.recorder.withText.isEmpty)
        #expect(rig.recorder.text.state == .empty && !rig.recorder.isTextSaved && rig.recorder.message != .deleteFailed)
    }

    @Test func aFailedDeleteIsSaidAndTheRecordingStaysInTheList() async throws {
        let rig = rig()
        await rig.recordOne()
        try await finishText(rig)
        let meeting = try #require(rig.recorder.meetings.first), path = meeting.directory.path(percentEncoded: false)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: path)
        await rig.recorder.delete(meeting)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: path)
        #expect(rig.recorder.message == .deleteFailed)
        #expect(rig.recorder.meetings.map(\.id) == [meeting.id] && rig.recorder.withText == [meeting.id])
    }
}
