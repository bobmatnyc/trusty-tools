import AVFAudio
import Foundation
import Testing
@testable import FileTranscript

struct SoundCopyTests {
    private let folder: URL
    private let sound: SoundCopy

    init() throws {
        folder = URL.temporaryDirectory.appending(path: "sound-copy-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        sound = SoundCopy(directory: folder.appending(path: "copies", directoryHint: .isDirectory))
    }
    private func clear() { try? FileManager.default.removeItem(at: folder) }

    /// The speaker step of the iPhone app reads the copy, so its own reader is the check.
    private func samples(of copy: URL) throws -> [Float] {
        let source = try WaveSamples(copy)
        var samples = [Float](repeating: 0, count: source.sampleCount)
        try samples.withUnsafeMutableBufferPointer { try source.copySamples(into: #require($0.baseAddress), offset: 0, count: source.sampleCount) }
        return samples
    }

    @Test(arguments: [("a.wav", kAudioFormatLinearPCM), ("a.aiff", kAudioFormatLinearPCM), ("a.caf", kAudioFormatLinearPCM),
                      ("a.m4a", kAudioFormatMPEG4AAC)])
    func commonFormatsBecomeOneFormat(_ name: String, _ type: AudioFormatID) async throws {
        defer { clear() }
        let file = folder.appending(path: name), copy = sound.newFile()
        try makeSound(at: file, type: type, seconds: 2)
        let before = try Data(contentsOf: file)
        try await sound.make(of: file, at: copy) { _ in }
        let samples = try samples(of: copy)
        #expect(abs(Double(samples.count) / 16_000 - 2) < 0.1)
        #expect(samples.contains { abs($0) > 0.3 }, "the tone is there")
        #expect(try Data(contentsOf: file) == before, "the original is as before")
        let rights = try FileManager.default.attributesOfItem(atPath: copy.path(percentEncoded: false))[.posixPermissions] as? Int
        #expect(rights == 0o600)
    }

    /// One person on each channel is common for recorded calls.
    @Test func theSecondChannelIsHeardToo() async throws {
        defer { clear() }
        let file = folder.appending(path: "call.wav"), copy = sound.newFile()
        try makeSound(at: file, tones: [nil, 440])
        try await sound.make(of: file, at: copy) { _ in }
        #expect(try samples(of: copy).contains { abs($0) > 0.2 })
    }

    @Test func aFileThatIsNoSoundIsUnreadable() async throws {
        defer { clear() }
        let file = folder.appending(path: "note.mp3")
        try Data("this is no sound".utf8).write(to: file)
        await #expect(throws: FileProblem.unreadable) { try await sound.make(of: file, at: sound.newFile()) { _ in } }
        await #expect(throws: FileProblem.unreadable) { try await sound.make(of: folder.appending(path: "gone.wav"), at: sound.newFile()) { _ in } }
    }

    @Test func theLimitIsThreeHours() async throws {
        defer { clear() }
        #expect(sound.maximumSeconds == 3 * 3_600)
        #expect(FileProblem.tooLong.line.contains("3 hours"))
        let short = SoundCopy(directory: sound.directory, maximumSeconds: 1)
        let file = folder.appending(path: "long.wav")
        try makeSound(at: file, seconds: 1.5)
        let copy = short.newFile()
        await #expect(throws: FileProblem.tooLong) { try await short.make(of: file, at: copy) { _ in } }
        #expect(!FileManager.default.fileExists(atPath: copy.path(percentEncoded: false)), "refused before a copy is made")
    }

    /// AVFoundation alone loses some seconds before the cut, by chance.
    @Test(arguments: [("cut.m4a", 0.1), ("cut.m4a", 0.5), ("cut.m4a", 0.9), ("cut.m4a", 0.98), ("cut.caf", 0.5)])
    func allSoundBeforeTheCutIsRead(name: String, part: Double) async throws {
        defer { clear() }
        let file = folder.appending(path: name)
        let there = try makeCutFile(at: file, part: part)
        for _ in 0..<3 {
            let copy = sound.newFile()
            try await sound.make(of: file, at: copy) { _ in }
            let samples = try WaveSamples(copy).sampleCount
            let seconds = Double(samples) / 16_000
            print("cut file \(name), part \(part): \(there) seconds there, \(seconds) read")
            #expect(seconds <= there && seconds >= there - 0.1)
            sound.remove(copy)
            #expect(try FileManager.default.contentsOfDirectory(atPath: sound.directory.path(percentEncoded: false)).isEmpty)
        }
    }

    /// The file can be larger than the free space.
    @Test func aCutFileIsCheckedBeforeItIsCopied() async throws {
        defer { clear() }
        let file = folder.appending(path: "cut.m4a")
        _ = try makeCutFile(at: file, part: 0.5)
        let size = Int64(try Data(contentsOf: file).count)
        // About 30 seconds of sound need 0.95 MB more.
        let small = SoundCopy(directory: sound.directory, freeBytes: { _ in size + 900_000 })
        await #expect(throws: FileProblem.noSpace) { try await small.make(of: file, at: small.newFile()) { _ in } }
        let short = SoundCopy(directory: sound.directory, maximumSeconds: 40, freeBytes: { _ in 0 })
        await #expect(throws: FileProblem.tooLong, "it states 60 seconds") { try await short.make(of: file, at: short.newFile()) { _ in } }
        #expect(try FileManager.default.contentsOfDirectory(atPath: sound.directory.path(percentEncoded: false)).isEmpty)
        let enough = SoundCopy(directory: sound.directory, freeBytes: { _ in size + 1_000_000 })
        try await enough.make(of: file, at: enough.newFile()) { _ in }
    }

    /// The end of the last packet is more than 64 bits can say, or more than macOS allows for a file.
    @Test func aPlaceThatNoFileCanHaveIsDamage() async throws {
        defer { clear() }
        let file = folder.appending(path: "wrong.m4a")
        let places: [(Int) -> Int64] = [{ Int64.max - Int64($0) + 3 }, { _ in 1 << 62 }]
        for place in places {
            try makeWrongIndex(at: file, place: place)
            var problem: FileProblem?
            do { try await sound.make(of: file, at: sound.newFile()) { _ in } } catch { problem = FileProblem(error) }
            #expect(problem == nil || problem == .unreadable, "the sound before it may be read, but the app must go on")
        }
    }

    /// Some programs write the largest number while they do not know the length.
    @Test func aWaveFileWithTheLargestLengthIsRead() async throws {
        defer { clear() }
        let file = folder.appending(path: "stream.wav"), copy = sound.newFile()
        try makeSound(at: file, seconds: 2)
        var bytes = try Data(contentsOf: file)
        let name = try #require(bytes.range(of: Data("data".utf8)))
        for place in [4, name.upperBound] { bytes.replaceSubrange(place..<place + 4, with: [0xFF, 0xFF, 0xFF, 0xFF]) }
        try bytes.write(to: file)
        try await sound.make(of: file, at: copy) { _ in }
        let samples = try WaveSamples(copy).sampleCount
        #expect(abs(Double(samples) / 16_000 - 2) < 0.1)
    }

    /// Damage in the middle is no early end.
    @Test func aDamagedFileStaysUnreadable() async throws {
        defer { clear() }
        let file = folder.appending(path: "damaged.m4a")
        try makeSound(at: file, type: kAudioFormatMPEG4AAC, seconds: 60)
        var bytes = try Data(contentsOf: file)
        for index in bytes.count / 2..<bytes.count / 2 + 20_000 { bytes[index] = UInt8(truncatingIfNeeded: index * 7_919) }
        try bytes.write(to: file)
        await #expect(throws: FileProblem.unreadable) { try await sound.make(of: file, at: sound.newFile()) { _ in } }
    }

    /// 1000 silent MP3 frames, 26 seconds, behind a header that promises 100.
    @Test func aFileThatIsLongerThanItSaysIsReadToItsEnd() async throws {
        defer { clear() }
        let start: [UInt8] = [0xFF, 0xFB, 0x90, 0xC4]
        var header = start + [UInt8](repeating: 0, count: 17) + Array("Xing".utf8)
        for number in [3, 100, 41_700] as [UInt32] { header += withUnsafeBytes(of: number.bigEndian, Array.init) }
        var bytes = Data(header + [UInt8](repeating: 0, count: 417 - header.count))
        for _ in 0..<1_000 { bytes += start + [UInt8](repeating: 0, count: 413) }
        let file = folder.appending(path: "longer.mp3"), copy = sound.newFile()
        try bytes.write(to: file)
        try await sound.make(of: file, at: copy) { _ in }
        let samples = try WaveSamples(copy).sampleCount
        #expect(abs(Double(samples) / 16_000 - 26.1) < 0.2)
        let short = SoundCopy(directory: sound.directory, maximumSeconds: 10)
        await #expect(throws: FileProblem.tooLong, "the limit counts what is there") {
            try await short.make(of: file, at: short.newFile()) { _ in }
        }
    }

    @Test func everyProblemSaysWhatHappened() {
        let problems: [FileProblem] = [.unreadable, .tooLong, .noSpeech, .noSpace, .textFailed, .downloadFailed, .unsupported("Not here.")]
        #expect(Set(problems.map(\.line)).count == problems.count)
        let full = NSError(domain: NSCocoaErrorDomain, code: 1, userInfo: [NSUnderlyingErrorKey: NSError(domain: NSPOSIXErrorDomain, code: Int(ENOSPC))])
        #expect(FileProblem(full) == .noSpace)
        #expect(FileProblem(TranscriptError.unavailable("Why")) == .unsupported("Why"))
        #expect(FileProblem(FakeError()) == .textFailed)
    }
}
