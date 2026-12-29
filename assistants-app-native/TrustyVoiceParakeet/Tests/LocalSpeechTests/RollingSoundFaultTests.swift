import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

/// The disk fails, not the engine.
@MainActor struct RollingSoundFaultTests {
    @Test func withoutASafeFileNothingIsRecorded() async throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "RollingSoundFaultTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let recording = TestRecording(RollingLoopTests.script, seconds: 24) {
            try RollingSound(in: folder) { _ in throw CocoaError(.fileWriteNoPermission) }
        }
        recording.start()
        recording.speak(to: 24)
        recording.loop.stop()
        await recording.ended()
        let code = CocoaError.Code.fileWriteNoPermission.rawValue
        #expect(recording.events == [.started(engine: "Fake", model: "Fake 1", language: "en"), .failed(.engine(code: code))])
        #expect(recording.engine.passes.isEmpty)
        // The fake delete left it there, without any sound.
        let left = try #require(try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil).first)
        #expect(try Data(contentsOf: left).isEmpty)
    }

    /// The disk is full in the middle: from then on the same file can only be read, so each write fails.
    @Test func aFailedWriteEndsWithoutFinalAndKeepsTheConfirmed() async throws {
        let file = FileManager.default.temporaryDirectory.appending(path: "RollingSoundFaultTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: file) }
        try Data().write(to: file)
        let both = open(file.path, O_RDWR), reading = open(file.path, O_RDONLY)
        try #require(both >= 0 && reading >= 0)
        defer { close(reading) }
        let recording = TestRecording(RollingLoopTests.script, seconds: 24) {
            RollingSound(file: FileHandle(fileDescriptor: both, closeOnDealloc: true))
        }
        recording.start()
        for second in 1...9 {
            recording.speak(to: Double(second))
            await eventually { recording.engine.passes.count >= second }
        }
        await eventually { !recording.confirmed.isEmpty }
        #expect(recording.text == RollingLoopTests.sentence)
        try #require(dup2(reading, both) == both)
        recording.speak(to: 24)
        recording.loop.stop()
        await recording.ended()
        guard case .failed(.engine)? = recording.events.last else { Issue.record("the full disk is not said"); return }
        #expect(recording.finals.isEmpty)
        #expect(recording.text == RollingLoopTests.sentence)
    }
}
