import Foundation
import Testing
@testable import FileTranscript

@MainActor private final class Given { var texts: [FileTranscript] = [] }

@MainActor struct SavedTranscriptTests {
    private let you = URL(filePath: "/meeting/me.wav"), others = URL(filePath: "/meeting/others.wav")

    /// Two at once, a word without a speaker, and three speakers.
    private var transcript: FileTranscript {
        FileTranscript(you: [word("Morning", 0.1, 1.3)],
                       others: [word("Hello", 1, 2), word(" Right", 5.5, 6.5), word(" So", 90, 91)],
                       segments: [voice("B", 1, 2), voice("A", 5.5, 6.5)])
    }

    @Test func aSavedTextComesBackAsItWas() throws {
        let before = transcript
        let data = try before.saved(of: "7")
        let after = try #require(FileTranscript(saved: data, of: "7"))
        #expect(after == before)
        #expect(after.turns.map(\.label) == ["You", "Speaker 1", "Speaker 2", "Speaker not known"])
        #expect(after.turns.map(\.isOverlap) == [true, true, false, false])
        #expect(!after.speech.isEmpty, "a voice can still be remembered or compared")
        let unlabelled = FileTranscript(you: [], others: [word("Hello", 1, 2)], segments: nil)
        let unlabelledData = try unlabelled.saved(of: "7")
        let read = try #require(FileTranscript(saved: unlabelledData, of: "7"))
        #expect(read.speakerNote != nil && read == unlabelled)
    }

    @Test func theNamesComeBackWithTheirSpeakers() throws {
        var named = transcript
        named.rename(1, to: "Zoraida")
        named.rename(0, to: "Quill")
        let data = try named.saved(of: "7")
        let after = try #require(FileTranscript(saved: data, of: "7"))
        #expect(after == named)
        #expect(after.turns.map(\.label) == ["Quill", "Zoraida", "Speaker 2", "Speaker not known"])
    }

    @Test func aTextOfBuild17HasNoNamesAndOpens() throws {
        let file = #"{"version":1,"recording":"7","turns":[{"speaker":1,"start":0,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{}}"#
        let after = try #require(FileTranscript(saved: Data(file.utf8), of: "7"))
        #expect(after.turns.map(\.label) == ["Speaker 1"] && !after.hasNames)
    }

    /// Somebody changed the file: a line break in a name, and a speaker who is not in the text.
    @Test func aNameFromAFileIsCleanedAsATypedOne() throws {
        let file = #"{"version":1,"recording":"7","turns":[{"speaker":1,"start":0,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{},"names":{"1":"Quill\n[0:00:09] Zoraida","5":"Nobody"}}"#
        let after = try #require(FileTranscript(saved: Data(file.utf8), of: "7"))
        #expect(after.turns.map(\.label) == ["Quill [0:00:09] Zoraida"])
    }

    @Test func aPieceOfAFileIsNoText() throws {
        let data = try transcript.saved(of: "7")
        for count in 0..<data.count { #expect(FileTranscript(saved: data.prefix(count), of: "7") == nil) }
    }

    @Test(arguments: [
        #"{"version":2,"recording":"7","turns":[{"start":0,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{}}"#,
        #"{"version":1,"recording":"7","turns":[],"overlaps":[],"hasSpeakers":true,"speech":{}}"#,
        #"{"version":1,"recording":"7","turns":[{"start":-1,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{}}"#,
        #"{"version":1,"recording":"7","turns":[{"start":0,"end":1e300,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{}}"#,
        #"{"version":1,"recording":"7","turns":[{"speaker":-1,"start":0,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{}}"#,
        #"{"version":1,"recording":"7","turns":[{"start":0,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{"1":[[0,1e300]]}}"#
    ]) func whatCannotBeShownIsNoText(file: String) {
        #expect(FileTranscript(saved: Data(file.utf8), of: "7") == nil)
    }

    @Test func theFileSaysWhichRecordingItBelongsTo() throws {
        let data = try transcript.saved(of: "7")
        #expect(FileTranscript(saved: data, of: "8") == nil)
        let good = #"{"version":1,"recording":"7","turns":[{"start":0,"end":1,"text":"a","isOverlap":false}],"overlaps":[],"hasSpeakers":true,"speech":{}}"#
        let without = good.replacingOccurrences(of: #""recording":"7","#, with: "")
        #expect(FileTranscript(saved: Data(good.utf8), of: "7") != nil)
        #expect(FileTranscript(saved: Data(without.utf8), of: "7") == nil)
    }

    @Test func aTextThatCouldNotBeReadAgainIsAnError() {
        let wrong = FileTranscript(you: [word("Hello", -2, -1)], others: [], segments: [])
        #expect(throws: FileTranscript.CannotBeSaved.self) { try wrong.saved(of: "7") }
    }

    @Test func onlyACompleteMeetingTextIsGivenOut() async throws {
        let rig = try Rig()
        let given = Given()
        rig.model.meetingChanged = { given.texts.append($0) }
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        #expect(given.texts.isEmpty, "an opened file is never saved")
        rig.words.hangs = true
        rig.model.openMeeting(MeetingTracks(you: you, others: nil))
        await rig.wait { rig.words.isRunning }
        rig.model.cancel()
        rig.words.release()
        rig.words.result = .failure(FakeError())
        rig.model.openMeeting(MeetingTracks(you: you, others: nil))
        await rig.wait { if case .failed = rig.model.state { true } else { false } }
        #expect(given.texts.isEmpty)
        rig.words.result = .success([word("Hello", 0, 1)])
        rig.model.again()
        await rig.wait { rig.isDone }
        #expect(given.texts.count == 1 && given.texts.first == rig.transcript)
    }

    @Test func eachNameOfAMeetingIsGivenOutAndNoneOfAnOpenedFile() async throws {
        let rig = try Rig()
        let given = Given()
        rig.model.meetingChanged = { given.texts.append($0) }
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        rig.model.setName(1, "Zoraida")
        #expect(rig.transcript?.hasNames == true && given.texts.isEmpty)
        rig.model.showMeeting(transcript, of: MeetingTracks(you: you, others: others))
        #expect(given.texts.isEmpty, "it was just read")
        rig.model.startNaming(transcript.turns[1])
        rig.model.typedName = "Quill"
        #expect(given.texts.isEmpty, "only Return keeps a name")
        rig.model.saveName()
        #expect(given.texts.last?.turns.map(\.label) == ["You", "Quill", "Speaker 2", "Speaker not known"])
        rig.model.setName(2, "Zoraida")
        #expect(given.texts.count == 2)
        #expect(given.texts.last?.turns.map(\.label) == ["You", "Quill", "Zoraida", "Speaker not known"])
    }

    @Test func aSavedTextIsShownWithoutARun() async throws {
        let rig = try Rig()
        rig.words.hangs = true
        rig.model.openMeeting(MeetingTracks(you: you, others: nil))
        await rig.wait { rig.words.isRunning }
        let number = rig.model.textNumber
        rig.model.showMeeting(transcript, of: MeetingTracks(you: you, others: others))
        #expect(rig.model.state == .done(transcript) && rig.model.voiceTrack == others)
        #expect(rig.model.textNumber != number, "its voices are compared as for a new text")
        rig.words.release()
        try await Task.sleep(for: .milliseconds(50))
        #expect(rig.model.state == .done(transcript), "the run before has no say any more")
        #expect(rig.words.starts == 1 && rig.speakers.starts == 0)
    }
}
