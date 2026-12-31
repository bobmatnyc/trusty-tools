import AVFoundation
import Foundation

/// A sound file as Core Audio gives it, part by part.
protocol SoundParts {
    /// The length that the file states. It can be wrong in both directions.
    var statedSeconds: Double { get }
    /// Nil at the end of the sound that is there. Throws `FileProblem.unreadable` for damaged sound.
    func next() throws -> AVAudioPCMBuffer?
}

/// Why: this is the exact way, and it reads on when a file states too short a length.
/// Test: `SoundCopyTests`
final class AudioFileParts: SoundParts {
    private static let framesPerPart: AVAudioFrameCount = 65_536
    private let file: AVAudioFile
    private let part: AVAudioPCMBuffer

    init?(_ url: URL) {
        guard let file = try? AVAudioFile(forReading: url),
              let part = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: Self.framesPerPart) else { return nil }
        self.file = file
        self.part = part
    }

    var statedSeconds: Double { Double(file.length) / file.processingFormat.sampleRate }

    /// macOS 26 throws at the end: without a code, or, where an M4A or CAF file is cut off, with `paramErr`. Damaged
    /// AAC gives another code. Damaged FLAC gives none, so it looks like an early end.
    func next() throws -> AVAudioPCMBuffer? {
        do { try file.read(into: part) } catch let error as NSError where [0, Int(eofErr), Int(paramErr)].contains(error.code) {
            return nil
        } catch { throw FileProblem.unreadable }
        return part.frameLength > 0 ? part : nil
    }
}

/// Why: AVFoundation reads a file that is cut off, and movies that Core Audio does not open.
/// Test: `allSoundBeforeTheCutIsRead`, `aFileThatEndsEarlyKeepsItsTextAndSaysSo`
final class AssetParts: SoundParts {
    let statedSeconds: Double
    private let reader: AVAssetReader
    private let output: AVAssetReaderTrackOutput

    /// Reads nothing after `end`.
    init?(_ url: URL, until end: CMTime? = nil) async {
        let asset = AVURLAsset(url: url)
        guard let track = try? await asset.loadTracks(withMediaType: .audio).first, let length = try? await asset.load(.duration),
              length.seconds.isFinite, let reader = try? AVAssetReader(asset: asset) else { return nil }
        let output = AVAssetReaderTrackOutput(track: track, outputSettings: [
            AVFormatIDKey: kAudioFormatLinearPCM, AVLinearPCMBitDepthKey: 32, AVLinearPCMIsFloatKey: true
        ])
        guard reader.canAdd(output) else { return nil }
        reader.add(output)
        if let end { reader.timeRange = CMTimeRange(start: .zero, end: end) }
        guard reader.startReading() else { return nil }
        statedSeconds = length.seconds
        self.reader = reader
        self.output = output
    }

    func next() throws -> AVAudioPCMBuffer? {
        while let sample = output.copyNextSampleBuffer() {
            let frames = sample.numSamples
            guard frames > 0 else { continue }
            guard let description = sample.formatDescription,
                  let part = AVAudioPCMBuffer(pcmFormat: AVAudioFormat(cmAudioFormatDescription: description),
                                              frameCapacity: AVAudioFrameCount(frames)) else { throw FileProblem.unreadable }
            part.frameLength = AVAudioFrameCount(frames)
            do { try sample.copyPCMData(fromRange: 0..<frames, into: part.mutableAudioBufferList) } catch { throw FileProblem.unreadable }
            return part
        }
        // `invalidSampleCursor`: the index names sound that is not in the file.
        guard reader.status == .completed || (reader.error as? AVError)?.code == .invalidSampleCursor else { throw FileProblem.unreadable }
        return nil
    }
}
