import Foundation
import Testing
@testable import FileTranscript

@MainActor struct FileTranscriptModelTests {
    @Test func aFileBecomesTurnsAndLeavesNoCopy() async throws {
        let rig = try Rig()
        let before = try Data(contentsOf: rig.file)
        rig.words.hangs = true
        rig.model.open(rig.file)
        await rig.wait { rig.words.isRunning }
        #expect(rig.copies.count == 1)
        #expect(rig.words.file != rig.file, "the engines see only the copy")
        rig.words.release()
        await rig.wait { rig.isDone }
        let turns = try #require(rig.transcript).turns
        #expect(turns.map(\.text) == ["Hello there", "Hi"])
        #expect(turns.map(\.label) == ["Speaker 1", "Speaker 2"])
        #expect(turns.map(\.isOverlap) == [true, false])
        #expect(rig.copies.isEmpty)
        #expect(try Data(contentsOf: rig.file) == before)
    }

    @Test func cancelReturnsAtOnceAndDeletesTheCopy() async throws {
        let rig = try Rig()
        rig.words.hangs = true
        rig.model.open(rig.file)
        await rig.wait { rig.words.isRunning }
        rig.model.cancel()
        // The engine still computes.
        #expect(rig.model.state == .cancelled)
        #expect(rig.copies.isEmpty)
        #expect(rig.words.isRunning)
        rig.words.release()
        for _ in 0..<50 { try await Task.sleep(for: .milliseconds(1)) }
        #expect(rig.model.state == .cancelled, "a late result has no say")
        #expect(rig.speakers.starts == 0)
        #expect(rig.copies.isEmpty)
    }

    @Test func aCancelWhileTheFileIsReadLeavesNothing() async throws {
        let rig = try Rig()
        rig.model.open(rig.file)
        rig.model.cancel()
        for _ in 0..<100 { try await Task.sleep(for: .milliseconds(1)) }
        #expect(rig.model.state == .cancelled)
        #expect(rig.copies.isEmpty)
        #expect(rig.words.starts == 0)
    }

    @Test func theNextStartDeletesWhatACrashLeft() throws {
        #expect(try Rig(leftover: true).copies.isEmpty)
    }

    @Test func aFailureDeletesTheCopyToo() async throws {
        let rig = try Rig()
        rig.words.result = .failure(FakeError())
        rig.model.open(rig.file)
        await rig.wait { rig.model.state == .failed(.textFailed) }
        #expect(rig.model.state == .failed(.textFailed))
        #expect(rig.copies.isEmpty)
        rig.words.result = .success([])
        rig.model.again()
        await rig.wait { rig.model.state == .failed(.noSpeech) }
        #expect(rig.model.state == .failed(.noSpeech))
        #expect(rig.speakers.starts == 0)
    }

    @Test func missingAppleFilesAreDownloadedOnlyByAClick() async throws {
        let rig = try Rig()
        rig.words.state = .needsDownload
        rig.model.open(rig.file)
        await rig.wait { rig.model.state == .needsAppleFiles }
        #expect(rig.model.state == .needsAppleFiles)
        #expect(rig.words.downloads == 0)
        #expect(rig.copies.isEmpty)
        rig.words.downloadFails = true
        rig.model.download()
        await rig.wait { rig.model.state == .failed(.downloadFailed) }
        #expect(rig.model.state == .failed(.downloadFailed))
        rig.words.downloadFails = false
        rig.model.again()
        await rig.wait { rig.model.state == .needsAppleFiles }
        rig.model.download()
        await rig.wait { rig.isDone }
        #expect(rig.isDone)
        #expect(rig.words.downloads == 2)
    }

    @Test func cancelStopsAppleDownloadToo() async throws {
        let rig = try Rig()
        rig.words.state = .needsDownload
        rig.words.downloadHangs = true
        rig.model.open(rig.file)
        await rig.wait { rig.model.state == .needsAppleFiles }
        rig.model.download()
        await rig.wait { rig.words.downloads == 1 }
        rig.model.cancel()
        #expect(rig.model.state == .cancelled)
        await rig.wait { rig.words.isDownloadStopped }
        #expect(rig.words.isDownloadStopped)
        #expect(rig.model.state == .cancelled)
    }

    /// Core Audio opens the longer one and refuses the shorter one.
    @Test(arguments: [0.5, 0.98]) func aFileThatEndsEarlyKeepsItsTextAndSaysSo(part: Double) async throws {
        let rig = try Rig()
        let cut = rig.folder.appending(path: "cut.m4a")
        let there = try makeCutFile(at: cut, part: part)
        rig.model.open(cut)
        await rig.wait { rig.isDone || rig.model.state == .failed(.unreadable) }
        let transcript = try #require(rig.transcript, "the part that is there is useful")
        #expect(transcript.turns.map(\.text) == ["Hello there", "Hi"])
        let line = transcript.copyText.prefix { $0 != "\n" }
        print("cut file, part \(part): \(there) seconds there. \(line)")
        // Two times only when a full second lies between them.
        let times = [there - 0.1, there].map { "0:00:\(Int($0))" }
        #expect(times.contains { line == "This file ends earlier than it says. The text covers the first \($0)." })
        #expect(rig.copies.isEmpty)
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.copyText.contains("earlier") == false, "a complete file has no such line")
    }

    @Test func aCutFileNeverLooksComplete() async throws {
        let rig = try Rig()
        let cut = rig.folder.appending(path: "cut.m4a")
        try makeCutFile(at: cut, part: 0.5)
        rig.words.result = .success([])
        rig.model.open(cut)
        await rig.wait { if case .failed = rig.model.state { true } else { false } }
        guard case .failed(let problem) = rig.model.state else { return #expect(Bool(false), "no speech is a failure") }
        #expect(problem.line.hasPrefix("No speech was found in this file. This file ends earlier than it says."))
        rig.words.result = .success([word("Hello", 0, 1)])
        rig.speakers.result = .failure(FakeError())
        rig.model.again()
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.speakerNote == "The speakers could not be told apart.")
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        #expect(rig.transcript?.speakerNote?.hasPrefix("The text is complete") == true)
    }

    @Test func dictationGoesFirstAndTheFileFinishesAfterwards() async throws {
        let rig = try Rig()
        rig.words.hangs = true
        rig.model.open(rig.file)
        await rig.wait { rig.words.isRunning }
        rig.model.dictation(usesApple: true)
        rig.words.release()
        await rig.wait { rig.model.state == .working(.waiting) }
        #expect(rig.model.state == .working(.waiting))
        #expect(rig.words.starts == 1)
        rig.model.dictation(usesApple: false)
        await rig.wait { rig.isDone }
        #expect(rig.isDone)
        #expect(rig.words.starts == 2)
        #expect(rig.copies.isEmpty)
    }

    @Test func aFileOpenedDuringADictationWaits() async throws {
        let rig = try Rig()
        rig.model.dictation(usesApple: true)
        rig.model.open(rig.file)
        await rig.wait { rig.model.state == .working(.waiting) }
        #expect(rig.words.starts == 0)
        rig.model.cancel()
        #expect(rig.model.state == .cancelled)
        #expect(rig.copies.isEmpty)
        rig.model.again()
        await rig.wait { rig.model.state == .working(.waiting) }
        rig.model.dictation(usesApple: false)
        await rig.wait { rig.isDone }
        #expect(rig.isDone)
    }

    @Test func aFailedSpeakerStepKeepsTheText() async throws {
        let rig = try Rig()
        rig.speakers.result = .failure(FakeError())
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        let transcript = try #require(rig.transcript)
        #expect(!transcript.hasSpeakers)
        #expect(transcript.turns.map(\.speaker) == [nil])
        #expect(transcript.turns.map(\.text) == ["Hello there Hi"])
    }

    @Test func anotherFileReplacesTheFirst() async throws {
        let rig = try Rig()
        rig.words.hangs = true
        rig.model.open(rig.file)
        await rig.wait { rig.words.isRunning }
        let second = rig.folder.appending(path: "second.wav")
        try makeSound(at: second)
        rig.model.open(second)
        #expect(rig.model.file == second)
        #expect(rig.copies.isEmpty)
        rig.words.release()
        await rig.wait { rig.isDone }
        #expect(rig.isDone)
        #expect(rig.words.starts == 2)
        #expect(rig.speakers.starts == 1)
    }

    @Test func closingDropsTheTranscript() async throws {
        let rig = try Rig()
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        rig.model.close()
        #expect(rig.model.state == .empty)
        #expect(rig.model.file == nil)
        rig.model.copyAll()
        #expect(rig.clipboard.isEmpty)
    }

    @Test func copyTakesAllOrOneTurn() async throws {
        let rig = try Rig()
        rig.model.open(rig.file)
        await rig.wait { rig.isDone }
        let transcript = try #require(rig.transcript)
        rig.model.copyAll()
        #expect(rig.model.copied == .all)
        rig.model.copy(transcript.turns[1])
        #expect(rig.model.copied == .turn(1))
        #expect(rig.clipboard == [transcript.copyText, transcript.turns[1].copyText])
    }

    @Test func progressNeverGoesBack() async throws {
        let rig = try Rig()
        rig.words.hangs = true
        rig.model.open(rig.file)
        await rig.wait { rig.words.isRunning }
        rig.words.report?(0.6)
        await rig.wait { rig.model.state == .working(.words(0.6)) }
        rig.words.report?(0.3)
        for _ in 0..<20 { await Task.yield() }
        #expect(rig.model.state == .working(.words(0.6)))
        rig.model.close()
        rig.words.release()
    }
}
