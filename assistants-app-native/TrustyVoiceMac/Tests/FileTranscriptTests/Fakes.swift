import AVFAudio
import Foundation
@testable import FileTranscript

struct FakeError: Error {}

func word(_ text: String, _ start: Double, _ end: Double) -> TimedWord { TimedWord(text: text, start: start, end: end) }
func voice(_ speaker: String, _ start: Double, _ end: Double) -> SpeakerSegment { SpeakerSegment(speaker: speaker, start: start, end: end) }

@MainActor final class FakeWords: WordSource {
    var state = WordAvailability.ready
    var result: Result<[TimedWord], any Error> = .success([word("Hello", 0, 1), word(" there", 1, 2), word(" Hi", 2, 3)])
    /// Words of one file, by its name; `result` for the others.
    var byName: [String: [TimedWord]] = [:]
    var downloadFails = false
    /// A run waits until `release`; a cancel does not end it, as with an engine that computes.
    var hangs = false
    /// A download runs until its task is cancelled.
    var downloadHangs = false
    private(set) var isDownloadStopped = false
    private(set) var starts = 0, downloads = 0
    private(set) var file: URL?
    private(set) var report: (@Sendable (Double) -> Void)?
    private var held: [CheckedContinuation<Void, Never>] = []
    var isRunning: Bool { !held.isEmpty }

    func release() {
        hangs = false
        held.forEach { $0.resume() }
        held = []
    }
    func availability() async -> WordAvailability { state }
    func download() async throws {
        downloads += 1
        if downloadHangs {
            do { try await Task.sleep(for: .seconds(60)) } catch {
                isDownloadStopped = true
                throw error
            }
        }
        if downloadFails { throw FakeError() }
        state = .ready
    }
    func words(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [TimedWord] {
        starts += 1
        self.file = file
        report = progress
        if hangs { await withCheckedContinuation { held.append($0) } }
        try Task.checkCancellation()
        if case .success = result, let words = byName[file.lastPathComponent] { return words }
        return try result.get()
    }
}

@MainActor final class FakeSpeakers: SpeakerSource {
    var result: Result<[SpeakerSegment], any Error> = .success([voice("B", 0, 2), voice("A", 1.9, 3)])
    private(set) var starts = 0
    func segments(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [SpeakerSegment] {
        starts += 1
        return try result.get()
    }
}

@MainActor final class FakeClipboard { var texts: [String] = [] }

/// The model with fake engines, a real sound file and a folder of its own.
@MainActor final class Rig {
    let words = FakeWords(), speakers = FakeSpeakers()
    let folder = URL.temporaryDirectory.appending(path: "file-transcript-\(UUID().uuidString)", directoryHint: .isDirectory)
    let model: FileTranscriptModel
    private let board = FakeClipboard()
    var clipboard: [String] { board.texts }
    var file: URL { folder.appending(path: "meeting.wav") }
    var copies: [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: folder.appending(path: "copies").path(percentEncoded: false))) ?? []
    }

    init(leftover: Bool = false) throws {
        let copies = folder.appending(path: "copies", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: copies, withIntermediateDirectories: true)
        if leftover { try Data("old sound".utf8).write(to: copies.appending(path: "old.wav")) }
        model = FileTranscriptModel(sound: SoundCopy(directory: copies), words: words, speakers: speakers) { [board] text, done in
            board.texts.append(text)
            done()
        }
        try makeSound(at: file)
    }
    deinit { try? FileManager.default.removeItem(at: folder) }

    /// Real time, because the copy is made off the main actor. A test fails instead of waiting for ever.
    func wait(until done: () -> Bool) async {
        for _ in 0..<5_000 where !done() { try? await Task.sleep(for: .milliseconds(1)) }
    }
    var isDone: Bool { transcript != nil }
    var transcript: FileTranscript? { if case .done(let transcript) = model.state { transcript } else { nil } }
}

/// A minute of M4A or CAF with its index at the front, of which only the first part is there, as after a broken download.
/// Gives the seconds of all packets that are complete in it, from the table of their sizes. The sound itself is up to
/// a tenth of a second shorter, because the encoder starts with about 0.05 seconds that are no sound.
func makeCutFile(at file: URL, part: Double) throws -> Double {
    try makeSound(at: file, type: kAudioFormatMPEG4AAC, seconds: 60)
    let whole = try Data(contentsOf: file)
    let kept = Int(Double(whole.count) * part)
    try whole.prefix(kept).write(to: file)
    var (sizes, end) = try file.pathExtension == "caf" ? packetsOfCAF(whole) : packetsOfM4A(whole)
    guard end + sizes.reduce(0, +) <= whole.count else { throw FakeError() }
    var packets = 0
    while let size = sizes.first, end + size <= kept {
        end += size
        packets += 1
        sizes.removeFirst()
    }
    return Double(packets * 1_024) / 44_100
}

/// macOS made a file that a test cannot use.
struct WrongTestFile: Error { let reason: String }

/// The size of each packet, and where the first one starts.
private func packetsOfM4A(_ whole: Data) throws -> (sizes: [Int], start: Int) {
    guard let table = whole.range(of: Data("stsz".utf8)), let sound = whole.range(of: Data("mdat".utf8)),
          table.lowerBound < sound.lowerBound else { throw FakeError() }
    let first = table.upperBound + 12
    return ((0..<whole.number(at: first - 4)).map { whole.number(at: first + 4 * $0) }, sound.upperBound)
}

/// Here a size has seven bits in each byte, and the highest bit says that one more follows.
private func packetsOfCAF(_ whole: Data) throws -> (sizes: [Int], start: Int) {
    guard let table = whole.range(of: Data("pakt".utf8)) else { throw WrongTestFile(reason: "This CAF file has no packet table.") }
    let count = whole.number(at: table.upperBound + 12)
    var sizes: [Int] = [], size = 0, place = table.upperBound + 32
    while sizes.count < count, place < whole.count {
        size = size << 7 | Int(whole[place] & 0x7F)
        if whole[place] < 0x80 {
            sizes.append(size)
            size = 0
        }
        place += 1
    }
    guard let sound = whole.range(of: Data("data".utf8), in: place..<whole.count) else {
        throw WrongTestFile(reason: "macOS wrote the packet table after the sound, so a cut file has none, and this test needs another file.")
    }
    return (sizes, sound.upperBound + 12)
}

/// A minute of M4A whose index has 64 bits for each place, and names a wrong one for the last chunk. `place` gets the
/// size of that chunk.
func makeWrongIndex(at file: URL, place: (Int) -> Int64) throws {
    try makeSound(at: file, type: kAudioFormatMPEG4AAC, seconds: 60)
    var whole = try Data(contentsOf: file)
    guard let table = whole.range(of: Data("stco".utf8)),
          let free = whole.range(of: Data("free".utf8), in: table.upperBound..<whole.count) else { throw FakeError() }
    let first = table.upperBound + 8, count = whole.number(at: first - 4), growth = 4 * count
    var places = (0..<count).map { Int64(whole.number(at: first + 4 * $0)) }
    guard let last = places.last, whole.number(at: free.lowerBound - 4) >= growth + 8 else { throw FakeError() }
    places[count - 1] = place(whole.count - Int(last))
    // The unused bytes after the index give the room, so the sound stays where it is.
    whole.add(-growth, at: free.lowerBound - 4)
    whole.removeSubrange(free.upperBound..<free.upperBound + growth)
    whole.replaceSubrange(first..<first + growth, with: places.flatMap { withUnsafeBytes(of: $0.bigEndian, Array.init) })
    whole.replaceSubrange(table, with: Data("co64".utf8))
    for name in ["moov", "trak", "mdia", "minf", "stbl", "co64"] {
        guard let part = whole.range(of: Data(name.utf8)) else { throw FakeError() }
        whole.add(growth, at: part.lowerBound - 4)
    }
    try whole.write(to: file)
}

private extension Data {
    /// 32 bits, the highest byte first.
    func number(at place: Int) -> Int { self[place..<place + 4].reduce(0) { $0 << 8 | Int($1) } }
    mutating func add(_ more: Int, at place: Int) {
        // Without `Swift.` this is the method of `Data`.
        let new = Swift.withUnsafeBytes(of: UInt32(number(at: place) + more).bigEndian, Array.init)
        replaceSubrange(place..<place + 4, with: new)
    }
}

/// A tone for each channel; nil is silence.
func makeSound(at file: URL, type: AudioFormatID = kAudioFormatLinearPCM, seconds: Double = 1, rate: Double = 44_100,
               tones: [Double?] = [440, 440]) throws {
    var settings: [String: Any] = [AVFormatIDKey: type, AVSampleRateKey: rate, AVNumberOfChannelsKey: tones.count]
    if type == kAudioFormatLinearPCM { settings[AVLinearPCMBitDepthKey] = 16 }
    if file.pathExtension == "aiff" { settings[AVLinearPCMIsBigEndianKey] = true }
    let sound = try AVAudioFile(forWriting: file, settings: settings)
    let frames = Int(seconds * rate)
    guard let buffer = AVAudioPCMBuffer(pcmFormat: sound.processingFormat, frameCapacity: AVAudioFrameCount(frames)),
          let data = buffer.floatChannelData else { throw FakeError() }
    for (channel, tone) in tones.enumerated() {
        for frame in 0..<frames { data[channel][frame] = tone.map { Float(0.5 * sin(2 * .pi * $0 * Double(frame) / rate)) } ?? 0 }
    }
    buffer.frameLength = AVAudioFrameCount(frames)
    try sound.write(from: buffer)
}
