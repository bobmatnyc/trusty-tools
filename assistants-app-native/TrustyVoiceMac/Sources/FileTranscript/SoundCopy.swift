import AVFAudio
import Foundation

/// What is in a copy.
struct CopiedSound: Equatable, Sendable {
    let seconds: Double
    /// The original states more sound than it has, for example after an interrupted download.
    let endsEarly: Bool
}

/// Why: both engines read a file in one simple format, and the user's own file must stay as it is.
/// What: a temporary copy, 16 kHz mono with 16 bits, of which an hour is 115 MB. All channels are mixed, because a
/// recording can have each person on a channel of their own. The original is opened for reading only. The copy has
/// the owner as its only reader. Whoever makes one removes it.
/// Test: `SoundCopyTests`
struct SoundCopy: Sendable {
    static let maximumHours = 3

    /// Holds nothing but copies.
    let directory: URL
    var maximumSeconds = Double(maximumHours * 3_600)
    /// On the disk with this directory; nil when macOS does not tell.
    var freeBytes: @Sendable (URL) -> Int64? = { directory in
        // Not the stored URL: that would remember the first answer.
        let fresh = URL(filePath: directory.path(percentEncoded: false), directoryHint: .isDirectory)
        return try? fresh.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]).volumeAvailableCapacityForImportantUsage
    }

    static let live = SoundCopy(directory: URL.temporaryDirectory.appending(path: "io.trusty.voice.mac.recordings",
                                                                          directoryHint: .isDirectory))

    func newFile() -> URL { directory.appending(path: "\(UUID().uuidString).wav") }

    /// Safe when there is no such file.
    func remove(_ file: URL) { try? FileManager.default.removeItem(at: file) }

    /// Only one Trusty Voice runs at a time, so at the start and the end of the app all copies are old.
    func removeAll() { try? FileManager.default.removeItem(at: directory) }

    /// Copies the sound that is there, whatever length the file states. It blocks, so never call it on the main actor.
    @discardableResult
    func make(of original: URL, at copy: URL, progress: (Double) -> Void) async throws -> CopiedSound {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        // Exists only for a file that is cut off.
        let filled = directory.appending(path: "\(UUID().uuidString).\(original.pathExtension)")
        defer { remove(filled) }
        guard let source = try await parts(of: original, filled: filled) else { throw FileProblem.unreadable }
        let stated = source.statedSeconds
        guard stated <= maximumSeconds else { throw FileProblem.tooLong }
        try Task.checkCancellation()
        let file = try WaveFile(creating: copy)
        var resampler = SpeechResampler()
        var samples = 0
        func seconds() -> Double { Double(samples) / Double(WaveFile.sampleRate) }
        func write(_ new: [Float]) throws {
            samples += new.count
            // The stated length can be too short.
            guard seconds() <= maximumSeconds + 1 else { throw FileProblem.tooLong }
            try file.append(WaveFile.pcm(new))
        }
        var isDone = false
        while !isDone {
            try Task.checkCancellation()
            // Three hours of buffers must not wait for the end.
            try autoreleasepool {
                guard let part = try source.next() else {
                    isDone = true
                    return
                }
                let converted: [Float]
                do { converted = try resampler.convert(Self.mixed(part)) } catch { throw FileProblem.unreadable }
                try write(converted)
                if stated > 0 { progress(min(1, seconds() / stated)) }
            }
        }
        // An engine that is cancelled can end like a complete one.
        try Task.checkCancellation()
        let rest: [Float]
        do { rest = try resampler.flush() } catch { throw FileProblem.unreadable }
        try write(rest)
        guard samples > 0 else { throw FileProblem.unreadable }
        try file.finish(dataBytes: samples * WaveFile.bytesPerFrame)
        return CopiedSound(seconds: seconds(), endsEarly: stated - seconds() > 1)
    }

    private func parts(of original: URL, filled: URL) async throws -> (any SoundParts)? {
        if let cut = await CutFile(original) {
            // Before anything is written: the file can be large, and both copies need their space.
            guard cut.statedSeconds <= maximumSeconds else { throw FileProblem.tooLong }
            let needed = cut.bytes + Int64(min(cut.end.seconds, maximumSeconds) * Double(WaveFile.sampleRate * WaveFile.bytesPerFrame))
            if let free = freeBytes(directory), free < needed { throw FileProblem.noSpace }
            do { try cut.fill(filled) } catch let error as CancellationError { throw error } catch {
                throw FileProblem(error) == .noSpace ? FileProblem.noSpace : .unreadable
            }
            if let sound = await AssetParts(filled, until: cut.end) { return sound }
        }
        if let file = AudioFileParts(original) { return file }
        return await AssetParts(original)
    }

    /// The mean of all channels. Apple's converter would keep only the first one.
    private static func mixed(_ part: AVAudioPCMBuffer) throws -> AVAudioPCMBuffer {
        let channels = Int(part.format.channelCount)
        guard channels > 1 else { return part }
        guard let mono = AVAudioFormat(standardFormatWithSampleRate: part.format.sampleRate, channels: 1),
              let result = AVAudioPCMBuffer(pcmFormat: mono, frameCapacity: part.frameLength),
              let from = part.floatChannelData, let to = result.floatChannelData?[0] else { throw FileProblem.unreadable }
        result.frameLength = part.frameLength
        let frames = Int(part.frameLength), step = part.stride
        for frame in 0..<frames { to[frame] = from[0][frame * step] / Float(channels) }
        for channel in 1..<channels {
            for frame in 0..<frames { to[frame] += from[channel][frame * step] / Float(channels) }
        }
        return result
    }
}
