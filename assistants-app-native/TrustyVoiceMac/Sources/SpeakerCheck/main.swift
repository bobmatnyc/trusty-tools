import AVFAudio
import CryptoKit
import FileTranscript
import Foundation
import SpeakerScore

// Why: the speaker labels must be measured on sound with known turns, with the same code as in the app.
// What:
//   speaker-check ami <work> <models> <sound.wav> <annotations> <meeting> <from> <to> given|apple [download]
//   speaker-check voices <work> <models> <folder> given|apple [download]
//   speaker-check repeat <sound.wav> <seconds> <new.wav>
//   speaker-check long <work> <models> <sound.wav> given
// `ami` takes a part of one AMI meeting, in seconds. `voices` joins 01-Name.wav, 02-Name.wav ... of a folder, each
// with its words in 01-Name.txt. `given` labels the words of the reference and needs no Apple speech files. `apple` is
// the way of the app; only with `download` may macOS download Apple's files. <models> holds SpeakerModels/ and
// SpeakerModels.sha256. <work> is an existing folder, so that its owner can delete what an ended run leaves. `repeat`
// makes a long file, and `long` runs the speaker step on it with one word of text, for the time and memory. Prints numbers and no pass limit. Exit 1 only when a step does not work.
// Test: scripts/remote-speaker-test.sh

struct CheckFailure: Error { let line: String }

let rate = 16_000.0

func samples(of file: URL, from: Double = 0, to: Double = .infinity) throws -> [Float] {
    let sound = try AVAudioFile(forReading: file)
    let format = sound.processingFormat
    guard format.sampleRate == rate, format.channelCount == 1 else {
        throw CheckFailure(line: "\(file.lastPathComponent) is not 16 kHz mono")
    }
    let first = AVAudioFramePosition(from * rate), last = min(sound.length, to.isFinite ? AVAudioFramePosition(to * rate) : sound.length)
    guard last > first, let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(last - first)) else {
        throw CheckFailure(line: "\(file.lastPathComponent) ends before \(from) s")
    }
    sound.framePosition = first
    try sound.read(into: buffer, frameCount: AVAudioFrameCount(last - first))
    guard let data = buffer.floatChannelData?[0] else { throw CheckFailure(line: "no sound") }
    return Array(UnsafeBufferPointer(start: data, count: Int(buffer.frameLength)))
}

/// As often as `seconds` needs. The file is closed when this returns.
func write(_ samples: [Float], to file: URL, seconds: Double? = nil) throws {
    let settings: [String: Any] = [AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: rate, AVNumberOfChannelsKey: 1,
                                   AVLinearPCMBitDepthKey: 16, AVLinearPCMIsFloatKey: false]
    let sound = try AVAudioFile(forWriting: file, settings: settings)
    guard let buffer = AVAudioPCMBuffer(pcmFormat: sound.processingFormat, frameCapacity: AVAudioFrameCount(samples.count)),
          let data = buffer.floatChannelData?[0] else { throw CheckFailure(line: "no buffer") }
    for (index, sample) in samples.enumerated() { data[index] = sample }
    var rest = seconds.map { Int($0 * rate) } ?? samples.count
    while rest > 0, !samples.isEmpty {
        buffer.frameLength = AVAudioFrameCount(min(rest, samples.count))
        try sound.write(from: buffer)
        rest -= Int(buffer.frameLength)
    }
}

/// In small parts, because the peak memory of this program is measured.
func sum(of file: URL) throws -> SHA256Digest {
    let handle = try FileHandle(forReadingFrom: file)
    defer { try? handle.close() }
    var hash = SHA256(), isDone = false
    while !isDone {
        try autoreleasepool {
            let part = try handle.read(upToCount: 1 << 20) ?? Data()
            hash.update(data: part)
            isDone = part.isEmpty
        }
    }
    return hash.finalize()
}

func meeting(_ arguments: [String], into file: URL) throws -> Reference {
    let folder = URL(filePath: arguments[1], directoryHint: .isDirectory), name = arguments[2]
    guard let from = Double(arguments[3]), let to = Double(arguments[4]), to > from else { throw CheckFailure(line: "wrong times") }
    var words: [ReferenceWord] = [], turns: [ReferenceTurn] = []
    for person in ["A", "B", "C", "D", "E"] {
        // Most meetings have four people.
        guard let data = try? Data(contentsOf: folder.appending(path: "words/\(name).\(person).words.xml")) else { continue }
        words += try AMIFiles.words(in: data, speaker: person)
        turns += try AMIFiles.turns(in: Data(contentsOf: folder.appending(path: "segments/\(name).\(person).segments.xml")),
                                    speaker: person)
    }
    let part = Reference(words: words, turns: turns).part(from: from, to: to)
    guard part.words.count > 100, part.turns.count > 10 else { throw CheckFailure(line: "the annotations have too few words") }
    try write(samples(of: URL(filePath: arguments[0]), from: from, to: to), to: file)
    return part
}

/// The words of one clip get equal parts of its time, so their times are estimates.
func voices(in folder: URL, into file: URL) throws -> Reference {
    var all: [Float] = [], words: [ReferenceWord] = [], turns: [ReferenceTurn] = []
    let clips = try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
        .filter { $0.pathExtension == "wav" }.sorted { $0.lastPathComponent < $1.lastPathComponent }
    for clip in clips {
        guard let name = clip.deletingPathExtension().lastPathComponent.split(separator: "-").last.map(String.init) else { continue }
        let text = try String(contentsOf: clip.deletingPathExtension().appendingPathExtension("txt"), encoding: .utf8).split(whereSeparator: \.isWhitespace)
        let sound = try samples(of: clip), start = Double(all.count) / rate, length = Double(sound.count) / rate
        for (index, word) in text.enumerated() {
            words.append(ReferenceWord(speaker: name, start: start + length * Double(index) / Double(text.count),
                                       end: start + length * Double(index + 1) / Double(text.count), text: String(word)))
        }
        turns.append(ReferenceTurn(speaker: name, start: start, end: start + length))
        all += sound + [Float](repeating: 0, count: Int(rate / 2))
    }
    guard !turns.isEmpty else { throw CheckFailure(line: "no clips") }
    try write(all, to: file)
    return Reference(words: words, turns: turns)
}

@MainActor func label(_ file: URL, models: URL, work: URL, given: [GivenWord]?, mayDownload: Bool) async throws -> FileTranscript {
    let copies = work.appending(path: "copies", directoryHint: .isDirectory)
    let before = try sum(of: file)
    let model = FileTranscriptModel(checkIn: copies, models: models.appending(path: "SpeakerModels", directoryHint: .isDirectory),
                                    checksums: models.appending(path: "SpeakerModels.sha256"),
                                    locale: Locale(identifier: "en_US"), given: given)
    model.open(file)
    while true {
        try await Task.sleep(for: .milliseconds(200))
        switch model.state {
        case .empty, .cancelled: throw CheckFailure(line: "the run ended without a result")
        case .working, .downloading: continue
        case .needsAppleFiles:
            guard mayDownload else { throw CheckFailure(line: "Apple's speech files for en_US are missing on this Mac") }
            print("Apple's speech files are missing; macOS downloads them now")
            model.download()
        case .failed(let problem): throw CheckFailure(line: problem.line)
        case .done(let transcript):
            guard transcript.hasSpeakers else { throw CheckFailure(line: "the speaker step failed") }
            let rest = (try? FileManager.default.contentsOfDirectory(atPath: copies.path(percentEncoded: false))) ?? []
            guard rest.isEmpty else { throw CheckFailure(line: "a temporary copy is left") }
            guard try sum(of: file) == before else { throw CheckFailure(line: "the original changed") }
            return transcript
        }
    }
}

@MainActor func check(_ all: [String]) async throws {
    let usage = CheckFailure(line: "usage: see the top of Sources/SpeakerCheck/main.swift")
    let options = all.filter { ["given", "apple", "download"].contains($0) }
    let arguments = all.dropFirst().filter { !options.contains($0) }
    if arguments.count == 4, arguments[0] == "repeat", let seconds = Double(arguments[2]) {
        return try write(samples(of: URL(filePath: arguments[1])), to: URL(filePath: arguments[3]), seconds: seconds)
    }
    guard arguments.count >= 4, options.contains("given") != options.contains("apple") else { throw usage }
    let models = URL(filePath: arguments[2], directoryHint: .isDirectory)
    let work = URL(filePath: arguments[1], directoryHint: .isDirectory).appending(path: "speaker-check-\(UUID().uuidString)", directoryHint: .isDirectory)
    try FileManager.default.createDirectory(at: work, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: work) }
    var file = work.appending(path: "sound.wav")
    let reference: Reference
    switch (arguments[0], arguments.count) {
    case ("ami", 8): reference = try meeting(Array(arguments[3...]), into: file)
    case ("voices", 4): reference = try voices(in: URL(filePath: arguments[3], directoryHint: .isDirectory), into: file)
    case ("long", 4):
        file = URL(filePath: arguments[3])
        reference = Reference(words: [ReferenceWord(speaker: "A", start: 0, end: 1, text: "word")], turns: [])
    default: throw usage
    }
    let given = options.contains("given") ? reference.words.map { GivenWord(text: $0.text, start: $0.start, end: $0.end) } : nil
    let transcript = try await label(file, models: models, work: work, given: given, mayDownload: options.contains("download"))
    let score = Score(shown: transcript.turns.map { ShownTurn(speaker: $0.speaker, start: $0.start, end: $0.end, isOverlap: $0.isOverlap) },
                      overlaps: transcript.overlaps, reference: reference)
    if arguments[0] != "long" {
        print("WORDS from \(given == nil ? "Apple's recognition, as in the app" : "the reference"); \(transcript.turns.count) turns")
        score.lines.forEach { print($0) }
    }
    func time(_ seconds: Double) -> String { "\(seconds.formatted(.number.precision(.fractionLength(1)))) s" }
    let length = Double(try AVAudioFile(forReading: file).length) / rate
    print("TIME for \(time(length)) of sound: reading \(time(transcript.seconds.reading)), words \(time(transcript.seconds.words)), "
          + "speakers \(time(transcript.seconds.speakers))")
}

do {
    try await check(CommandLine.arguments)
    print("SPEAKER CHECK RAN")
} catch {
    print("SPEAKER CHECK FAILED: \((error as? CheckFailure)?.line ?? (error as? AMIFiles.Failure)?.line ?? String(describing: error))")
    exit(1)
}
