import AVFAudio
import Foundation
import SpeechEngines
import VoiceMacCore

// Why: Parakeet and Whisper must be proven with their real models before the user gets them, with the same code as in the app.
// What: engine-check <parakeet|whisper> <models folder> <samples folder> [download] [remove]. With whisper, `measure` instead
// of the last two only prints the numbers of each sample; see Measure.swift. Each sample is
// x.wav, 16 kHz mono, with its English words in x.txt. An empty x.txt means that no text at all may come.
// The words of a sample "…-quiet" must come too; with Whisper they must be uncertain, so that the app holds them, unless the
// rule for quiet speech accepts them.
// All words of a sample "…-pauses" must come, and no other. Loads the model, recognizes each sample, prints times
// and the edges at which a long sound was cut, and exits 1 when fewer than 8 of 10 words are right. It is not part of the app.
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

@MainActor func recognize(_ url: URL, with engine: any Transcriber) async throws -> Transcript {
    try await engine.begin(FileSound(url: url), broke: {})
    return await engine.finish()
}

/// The words of a sample; none when no text may come.
func expectedWords(of wave: URL) throws -> [String] {
    words(try String(contentsOf: wave.deletingPathExtension().appendingPathExtension("txt"), encoding: .utf8))
}

@MainActor func check(_ arguments: [String]) async throws {
    guard arguments.count >= 4, let id = EngineID(rawValue: arguments[1]), id != .apple else {
        throw CheckFailure(line: "usage: engine-check <parakeet|whisper> <models> <samples> [download] [remove] [measure]")
    }
    let isMeasuring = arguments.contains("measure")
    guard !isMeasuring || (id == .whisper && arguments.count == 5) else {
        throw CheckFailure(line: "measure is for whisper, and with nothing else: only Whisper has the numbers")
    }
    let models = URL(filePath: arguments[2], directoryHint: .isDirectory)
    let printParts: @Sendable ([Int], [SpokenPart]) -> Void = { edges, parts in
        print("EDGES \(edges.map { Double($0) / 16_000 })")
        for part in parts { print("PART \(part.start) to \(part.end):\(part.text)") }
    }
    let engine: any Transcriber = id == .whisper
        ? ModelTranscriber.whisper(in: models, locale: Locale(identifier: "en_US"), log: PrintLog(),
                                   heard: isMeasuring ? nil : printParts, read: read)
        : ModelTranscriber.parakeet(in: models, log: PrintLog(), read: read)
    if arguments.contains("download") {
        guard case .needsDownload = await engine.model() else { throw CheckFailure(line: "a model was there before") }
        try await timed("download and checksums") { try await engine.download { _ in } }
    }
    guard await engine.model() == .needsPreparing else { throw CheckFailure(line: "the model is not installed") }
    try await timed("prepare, checksums and load") { try await engine.prepare() }
    guard await engine.model() == .ready else { throw CheckFailure(line: "the model is not ready") }

    let files = try FileManager.default.contentsOfDirectory(at: URL(filePath: arguments[3]), includingPropertiesForKeys: nil)
    let waves = files.filter({ $0.pathExtension == "wav" }).sorted(by: { $0.path < $1.path })
    if isMeasuring { return try await measure(waves, with: engine) }
    var failures = 0
    for wave in waves {
        let name = wave.deletingPathExtension().lastPathComponent
        let hasPauses = name.hasSuffix("-pauses")
        let expected = try expectedWords(of: wave)
        let heard = try await timed("clip \(name)") { try await recognize(wave, with: engine) }
        // Order counts: the longest common subsequence of both word lists.
        let change = words(heard.text).difference(from: expected)
        let right = expected.count - change.removals.count
        let hasWords = hasPauses ? change.isEmpty : right * 10 >= expected.count * 8
        let isRight = heard.isComplete && hasWords && (!expected.isEmpty || heard.text.isEmpty)
            && (heard.isUncertain == (id == .whisper && name.hasSuffix("-quiet") && heard.numbers.quietVerdict != .insert))
        if !isRight { failures += 1 }
        print("\(isRight ? "RIGHT" : "WRONG") \(name): \(right) of \(expected.count) words\(heard.isUncertain ? ", held in the pane" : ""): \(heard.text)")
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
