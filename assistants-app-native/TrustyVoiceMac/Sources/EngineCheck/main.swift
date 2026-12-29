import AVFAudio
import Foundation
import SpeechEngines
import VoiceMacCore

// Why: Parakeet must be proven with its real model before the user gets it, with the same code as in the app.
// What: engine-check <models folder> <samples folder> [download] [remove]. Each sample is x.wav, 16 kHz mono,
// with its words in x.txt. Loads the model, recognizes each sample, prints times, and exits 1 when fewer
// than 8 of 10 words are right. It is not part of the app.
// Test: scripts/remote-model-test.sh

struct FileSound: Sound { let url: URL }
struct CheckFailure: Error { let line: String }
@MainActor final class PrintLog: EventLog { func note(_ event: LogEvent) { print("log: \(event)") } }

func words(_ text: String) -> [String] {
    text.lowercased().split { !$0.isLetter && !$0.isNumber && $0 != "'" }.map(String.init)
}

@MainActor func timed<Value>(_ name: String, _ work: () async throws -> Value) async throws -> Value {
    let start = ContinuousClock.now
    let value = try await work()
    print("TIME \(name): \((start.duration(to: .now) / .seconds(1)).formatted(.number.precision(.fractionLength(2)))) s")
    return value
}

let read: SoundReader = { sound, take in
    guard let sound = sound as? FileSound, let file = try? AVAudioFile(forReading: sound.url),
          file.processingFormat.sampleRate == 16_000, file.processingFormat.channelCount == 1,
          let buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: AVAudioFrameCount(file.length)),
          (try? file.read(into: buffer)) != nil, let data = buffer.floatChannelData?[0] else {
        return false
    }
    return take(Array(UnsafeBufferPointer(start: data, count: Int(buffer.frameLength))))
}

@MainActor func check(_ arguments: [String]) async throws {
    guard arguments.count >= 3 else { throw CheckFailure(line: "usage: engine-check <models> <samples> [download] [remove]") }
    let models = URL(filePath: arguments[1], directoryHint: .isDirectory)
    let engine = ModelTranscriber(store: .parakeet(in: models), recognizer: ParakeetRecognizer(.current),
                                  log: PrintLog(), read: read)
    if arguments.contains("download") {
        guard case .needsDownload = await engine.model() else { throw CheckFailure(line: "a model was there before") }
        try await timed("download and checksums") { try await engine.download { _ in } }
    }
    guard await engine.model() == .needsPreparing else { throw CheckFailure(line: "the model is not installed") }
    try await timed("checksums and load") { try await engine.prepare() }
    guard await engine.model() == .ready else { throw CheckFailure(line: "the model is not ready") }

    func recognize(_ url: URL) async throws -> Transcript {
        try await engine.begin(FileSound(url: url), broke: {})
        return await engine.finish()
    }
    var failures = 0
    let files = try FileManager.default.contentsOfDirectory(at: URL(filePath: arguments[2]), includingPropertiesForKeys: nil)
    for wave in files.filter({ $0.pathExtension == "wav" }).sorted(by: { $0.path < $1.path }) {
        let name = wave.deletingPathExtension().lastPathComponent
        let expected = words(try String(contentsOf: wave.deletingPathExtension().appendingPathExtension("txt"), encoding: .utf8))
        let heard = try await timed("clip \(name)") { try await recognize(wave) }
        // Order counts: the longest common subsequence of both word lists.
        let right = expected.count - words(heard.text).difference(from: expected).removals.count
        let isRight = heard.isComplete && right * 10 >= expected.count * 8
        if !isRight { failures += 1 }
        print("\(isRight ? "RIGHT" : "WRONG") \(name): \(right) of \(expected.count) words: \(heard.text)")
    }
    engine.unload()
    try await timed("load again in the same process") { try await engine.prepare() }
    if arguments.contains("remove") {
        try await engine.remove()
        guard case .needsDownload = await engine.model() else { throw CheckFailure(line: "the model is still there") }
        print("removed")
    }
    if failures > 0 { throw CheckFailure(line: "\(failures) clips are wrong") }
}

do {
    try await check(CommandLine.arguments)
    print("ENGINE CHECK PASSED")
} catch {
    print("ENGINE CHECK FAILED: \((error as? CheckFailure)?.line ?? String(describing: error))")
    exit(1)
}
