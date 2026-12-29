import FluidAudio
import Foundation
import os
import Testing
@testable import TrustyVoice

/// The real models of the app, on generated sound. Whether real people get the right labels needs a real device.
@Suite(.timeLimit(.minutes(10)), .serialized)
struct FluidSpeakerSourceTests {
    /// Two buzzing "voices" of different pitch and vowel, in turns of 3 seconds with short breaks.
    private func soundFile(seconds: Int) throws -> URL {
        let rate = Double(WaveFile.sampleRate)
        let voices: [(pitch: Double, formants: [Double])] = [(110, [700, 1_200, 2_600]), (220, [320, 2_300, 3_000])]
        let samples = (0..<seconds * WaveFile.sampleRate).map { index -> Float in
            let time = Double(index) / rate
            let voice = voices[Int(time / 3) % 2]
            let isBreak = time.truncatingRemainder(dividingBy: 3) > 2.6
            guard !isBreak else { return 0 }
            // Two syllables a second.
            let syllable: Double = max(0, sin(4 * Double.pi * time))
            let sincePulse: Double = time.truncatingRemainder(dividingBy: 1 / voice.pitch)
            var tone = 0.0
            for formant in voice.formants { tone += sin(2 * Double.pi * formant * sincePulse) }
            return Float(0.2 * syllable * tone * exp(-300 * sincePulse))
        }
        let url = URL.temporaryDirectory.appending(path: "voices-\(UUID().uuidString).wav")
        try (WaveFile.header(dataBytes: samples.count * WaveFile.bytesPerFrame) + WaveFile.pcm(samples)).write(to: url)
        return url
    }

    private func copies() throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: URL.temporaryDirectory.path(percentEncoded: false))
            .filter { $0.hasPrefix("fluidaudio") }
    }

    @available(iOS 26, *)
    @Test func theBundledModelsRunOnASound() async throws {
        let url = try soundFile(seconds: 24)
        defer { try? FileManager.default.removeItem(at: url) }
        let sound = try Data(contentsOf: url)
        let most = OSAllocatedUnfairLock(initialState: 0.0)
        let segments = try await FluidSpeakerSource().segments(in: url) { part in
            most.withLock { $0 = max($0, part) }
        }
        #expect(most.withLock { $0 } == 1, "the models saw the whole sound")
        for segment in segments {
            #expect(!segment.speaker.isEmpty)
            #expect(segment.start >= 0 && segment.start < segment.end)
            #expect(segment.start < 24)
        }
        #expect(try Data(contentsOf: url) == sound)
        #expect(try copies().isEmpty)
    }

    @available(iOS 26, *)
    @Test func aCancelEndsIt() async throws {
        let url = try soundFile(seconds: 60)
        defer { try? FileManager.default.removeItem(at: url) }
        let (steps, output) = AsyncStream.makeStream(of: Double.self)
        let task = Task { try await FluidSpeakerSource().segments(in: url) { output.yield($0) } }
        // The models are running.
        for await _ in steps { break }
        task.cancel()
        await #expect(throws: (any Error).self) { try await task.value }
        #expect(try copies().isEmpty)
    }

    /// A meeting of an hour must fit in the memory.
    @available(iOS 26, *)
    @Test func theBatchesAreSmall() {
        #expect(FluidSpeakerSource.config.segmentation.batchSize == 8)
        #expect(FluidSpeakerSource.config.embedding.batchSize == 8)
        #expect(FluidSpeakerSource.config.export.embeddingsPath == nil, "no voice data is written")
    }

    /// FluidAudio's own loader, which the app never calls, is refused the network too.
    @available(iOS 26, *)
    @Test func theDownloadsOfThePackageAreOff() async throws {
        _ = FluidSpeakerSource()
        #expect(ModelHub.offlineMode)
        let directory = URL.temporaryDirectory.appending(path: "models-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: directory) }
        await #expect(throws: DownloadError.self) { _ = try await OfflineDiarizerModels.load(from: directory) }
        let files = FileManager.default.enumerator(at: directory, includingPropertiesForKeys: nil)?.allObjects ?? []
        #expect(files.isEmpty)
    }
}
