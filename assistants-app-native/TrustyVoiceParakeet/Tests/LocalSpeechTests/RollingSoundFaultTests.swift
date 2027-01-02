import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

/// Its file cannot be deleted. Outside the main actor, as in the app: the closure belongs to no actor.
private func soundWithItsName(in folder: URL) throws -> RollingSound {
    try RollingSound(in: folder) { _ in throw CocoaError(.fileWriteNoPermission) }
}

/// The disk fails, not the engine.
@MainActor struct RollingSoundFaultTests {
    @Test func withoutASafeFileNothingIsRecorded() async throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "RollingSoundFaultTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let recording = TestRecording(RollingLoopTests.script, seconds: 24) { try soundWithItsName(in: folder) }
        recording.start()
        recording.speak(to: 24)
        recording.loop.stop()
        await recording.ended()
        let code = CocoaError.Code.fileWriteNoPermission.rawValue
        #expect(recording.events == [.started(engine: "Fake", model: "Fake 1", language: "en"), .failed(.engine(code: code))])
        #expect(recording.engine.passes.isEmpty)
        await eventually { recording.isMicrophoneOver }
        #expect(recording.isMicrophoneOver, "the app must not collect sound that nobody takes")
        // The fake delete left it there, without any sound.
        let left = try #require(try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil).first)
        #expect(try Data(contentsOf: left).isEmpty)
    }

    /// A file for the sound. After `fill` it can only be read, so each write fails, as on a full disk.
    @MainActor private final class Disk {
        private let file = FileManager.default.temporaryDirectory.appending(path: "RollingSoundFaultTests-\(UUID().uuidString)")
        private let both: Int32, reading: Int32

        init() throws {
            try Data().write(to: file)
            both = open(file.path, O_RDWR)
            reading = open(file.path, O_RDONLY)
            try #require(both >= 0 && reading >= 0)
        }
        deinit {
            close(reading)
            try? FileManager.default.removeItem(at: file)
        }
        func sound() -> RollingSound { RollingSound(file: FileHandle(fileDescriptor: both, closeOnDealloc: true)) }
        func fill() throws { try #require(dup2(reading, both) == both) }
    }

    /// Up to the first sentence, which is confirmed.
    private func firstSentence(on disk: Disk) async -> TestRecording {
        let recording = TestRecording(RollingLoopTests.script, seconds: 24) { disk.sound() }
        recording.start()
        for second in 1...9 {
            recording.speak(to: Double(second))
            await eventually { recording.engine.passes.count >= second }
        }
        await eventually { !recording.confirmed.isEmpty }
        #expect(recording.text == RollingLoopTests.sentence)
        return recording
    }

    /// Also during a hold, which may last an hour: the user is told now, not then.
    @Test(arguments: [false, true]) func aFailedWriteEndsWithoutFinalAndKeepsTheConfirmed(isHeld: Bool) async throws {
        let disk = try Disk(), recording = await firstSentence(on: disk)
        if isHeld {
            recording.loop.isHeld = true
            // Enough for a pass, so that the loop waits for the end of the hold.
            recording.speak(to: 12)
            await eventually { recording.loop.isWaiting }
            #expect(recording.loop.isWaiting)
        }
        try disk.fill()
        recording.speak(to: 24)
        await recording.ended()
        #expect(recording.hasEnded)
        guard case .failed(.engine)? = recording.events.last else { Issue.record("the full disk is not said"); return }
        #expect(recording.finals.isEmpty)
        #expect(recording.text == RollingLoopTests.sentence)
        await eventually { recording.isMicrophoneOver }
        #expect(recording.isMicrophoneOver, "the app must not collect sound that nobody takes")
        withExtendedLifetime(disk) {}
    }

    @Test(arguments: [false, true]) func aStopAndACancelEndTheSoundOfTheAppToo(isCancel: Bool) async {
        let recording = TestRecording(RollingLoopTests.script, seconds: 24)
        recording.start()
        recording.speak(to: 3)
        if isCancel { recording.loop.cancel() } else { recording.loop.stop() }
        await recording.ended()
        await eventually { recording.isMicrophoneOver }
        #expect(recording.isMicrophoneOver)
    }
}
