import Foundation
import Testing
@testable import FileTranscript

@MainActor struct MeetingTranscriptTests {
    private let you = URL(filePath: "/meeting/me.wav"), others = URL(filePath: "/meeting/others.wav")

    private func meeting() throws -> Rig {
        let rig = try Rig()
        rig.words.byName = ["me.wav": [word("Morning", 0, 1), word(" Yes", 7, 8)],
                            "others.wav": [word("Hello", 2, 3), word(" Right", 5.5, 6.5)]]
        rig.speakers.result = .success([voice("B", 2, 3), voice("A", 5.5, 6.5)])
        return rig
    }

    private func labels(_ rig: Rig) -> [String] { rig.transcript?.turns.map(\.label) ?? [] }

    @Test func theMicrophoneIsYouAndTheOtherTrackIsSplit() async throws {
        let rig = try meeting()
        rig.model.openMeeting(MeetingTracks(you: you, others: others))
        await rig.wait { rig.isDone }
        #expect(labels(rig) == ["You", "Speaker 1", "Speaker 2", "You"])
        #expect(rig.transcript?.turns.map(\.text) == ["Morning", "Hello", "Right", "Yes"])
        #expect(rig.transcript?.turns.map(\.id) == [0, 1, 2, 3])
        #expect(rig.transcript?.hasSpeakers == true && rig.transcript?.turns.contains(where: \.isOverlap) == false)
        #expect(rig.words.starts == 2 && rig.speakers.starts == 1 && rig.copies.isEmpty)
    }

    @Test func twoAtOnceAreMarked() async throws {
        let rig = try meeting()
        rig.words.byName["me.wav"] = [word("Wait", 2.5, 3)]
        rig.model.openMeeting(MeetingTracks(you: you, others: others))
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.turns.map(\.isOverlap) == [true, true, false])
    }

    @Test func aFailedSpeakerStepKeepsTheText() async throws {
        let rig = try meeting()
        rig.speakers.result = .failure(FakeError())
        rig.model.openMeeting(MeetingTracks(you: you, others: others))
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.hasSpeakers == false)
        #expect(labels(rig).first == "You" && labels(rig).contains("Speaker not known"))
    }

    @Test func inPersonTheMicrophoneIsSplit() async throws {
        let rig = try meeting()
        rig.words.byName["me.wav"] = [word("One", 2, 3), word(" Two", 5.5, 6.5)]
        rig.model.openMeeting(MeetingTracks(you: nil, others: you))
        await rig.wait { rig.isDone }
        #expect(labels(rig) == ["Speaker 1", "Speaker 2"])
        #expect(rig.words.starts == 1)
    }

    @Test func oneClickTriesBothTracksAgain() async throws {
        let rig = try meeting()
        rig.words.result = .failure(FakeError())
        rig.model.openMeeting(MeetingTracks(you: you, others: others))
        await rig.wait { rig.model.state == .failed(.textFailed) }
        rig.words.result = .success([])
        rig.model.again()
        await rig.wait { rig.isDone }
        #expect(labels(rig) == ["You", "Speaker 1", "Speaker 2", "You"])
    }
}
