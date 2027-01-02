import Foundation
import NamedVoices
import Testing
import VoiceMacCore
@testable import FileTranscript
@testable import MeetingTester

/// The names are made up. The user is the only speaker here, because telling speakers apart needs a real model.
@MainActor struct MeetingSavedNamesTests {
    /// A recording with a saved text and no name yet.
    private func recorded() async throws -> (rig: Rig, meeting: SavedMeeting) {
        let rig = Rig(words: [GivenWord(text: "Hello", start: 0, end: 1)])
        return (rig, try await addMeeting(rig))
    }

    private func addMeeting(_ rig: Rig) async throws -> SavedMeeting {
        await rig.recordOne()
        let meeting = try #require(rig.recorder.meetings.first)
        let tracks = try #require(rig.texts.last)
        rig.recorder.text.openMeeting(MeetingTracks(you: tracks.you, others: nil))
        await rig.wait { labels(rig.recorder) == ["You"] }
        #expect(rig.recorder.isTextSaved && rig.recorder.textOf == meeting.id)
        return meeting
    }

    private func labels(_ recorder: MeetingTesterModel) -> [String] {
        if case .done(let transcript) = recorder.text.state { transcript.turns.map(\.label) } else { [] }
    }

    private func savedLabels(_ rig: Rig, _ meeting: SavedMeeting) -> [String]? {
        rig.store.text(of: meeting.id)?.turns.map(\.label)
    }

    private func name(_ name: String, in recorder: MeetingTesterModel) throws {
        guard case .done(let transcript) = recorder.text.state else { throw FakeError() }
        recorder.text.startNaming(try #require(transcript.turns.first))
        recorder.text.typedName = name
        recorder.text.saveName()
    }

    /// Another start of the app with the same recordings.
    private func restarted(_ rig: Rig) async -> MeetingTesterModel {
        let none = newFolder()
        let text = FileTranscriptModel(checkIn: none, models: none, checksums: none, locale: .current, given: [])
        let ports = MeetingPorts(capture: FakeCapture(), player: FakePlayer(), microphoneIsAllowed: { true }, freeBytes: { nil }, now: { 0 },
                                 makeText: { _ in }, closeText: { _ in }, pause: { _ in })
        let recorder = MeetingTesterModel(desk: rig.desk, ports: ports, store: rig.store, text: text)
        await recorder.settle()
        return recorder
    }

    @Test func aNameIsThereAfterARestartAndCanBeChanged() async throws {
        let (rig, meeting) = try await recorded()
        try name("Quill", in: rig.recorder)
        #expect(rig.recorder.isTextSaved && rig.recorder.message != .textNotSaved)
        let later = await restarted(rig)
        later.showText(meeting)
        #expect(labels(later) == ["Quill"])
        try name("Zoraida", in: later)
        #expect(savedLabels(rig, meeting) == ["Zoraida"], "also in a text that was opened again")
        try name("", in: later)
        #expect(savedLabels(rig, meeting) == ["You"], "the user takes it away")
    }

    @Test func aTextOfBuild17OpensAndTakesAName() async throws {
        let (rig, meeting) = try await recorded()
        let file = #"{"version":1,"recording":"\#(meeting.id)","turns":[{"speaker":0,"start":0,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{}}"#
        try Data(file.utf8).write(to: meeting.directory.appending(path: "transcript.json"))
        let later = await restarted(rig)
        later.showText(meeting)
        #expect(labels(later) == ["You"] && later.message != .textUnreadable)
        try name("Quill", in: later)
        #expect(savedLabels(rig, meeting) == ["Quill"])
    }

    @Test func aNameThatCannotBeSavedIsSaidAndNotCountedAsSaved() async throws {
        let (rig, meeting) = try await recorded()
        let path = meeting.directory.path(percentEncoded: false)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: path)
        try name("Quill", in: rig.recorder)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: path)
        #expect(rig.recorder.message == .textNotSaved && !rig.recorder.isTextSaved)
        #expect(labels(rig.recorder) == ["Quill"], "it stays on the screen")
        #expect(savedLabels(rig, meeting) == ["You"], "the text from before")
        try name("Quill", in: rig.recorder)
        #expect(rig.recorder.message == nil && rig.recorder.isTextSaved, "the next try works")
        #expect(savedLabels(rig, meeting) == ["Quill"])
    }

    @Test(arguments: [false, true]) func aDeletedVoiceLeavesItsNameInEveryText(isAll: Bool) async throws {
        let (rig, older) = try await recorded()
        try name("Quill", in: rig.recorder)
        let open = try await addMeeting(rig)
        try name("Quill", in: rig.recorder)
        let folder = newFolder()
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = VoiceStore(directory: folder, keys: TesterKeys())
        try store.write([person("Quill", [1, 0, 0])])
        let voices = MeetingVoices(text: rig.recorder.text, store: store, embedder: FakeEmbedder())
        if isAll { voices.deleteAll() } else { voices.delete("Quill") }
        #expect(!voices.hasVoices && voices.message == nil)
        #expect(labels(rig.recorder) == ["Quill"])
        #expect(savedLabels(rig, open) == ["Quill"] && savedLabels(rig, older) == ["Quill"])
    }

    @Test func deletingTheRecordingDeletesTheNamesToo() async throws {
        let (rig, meeting) = try await recorded()
        try name("Quill", in: rig.recorder)
        let files = try FileManager.default.contentsOfDirectory(atPath: meeting.directory.path(percentEncoded: false))
        #expect(Set(files) == ["me.wav", "others.wav", "about.json", "transcript.json"], "the name is in no other file")
        await rig.recorder.delete(meeting)
        #expect(rig.folders.isEmpty && rig.recorder.text.state == .empty)
    }
}
