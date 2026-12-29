import FluidAudio
import Foundation

enum SpeakerSources {
    /// Nil below iOS 26: there are no words to label, so no speaker model is ever loaded there.
    static func current() -> (any SpeakerSource)? {
        if #available(iOS 26, *) { FluidSpeakerSource() } else { nil }
    }
}

/// Why: Apple's transcriber does not tell speakers apart. FluidAudio does, on the device.
/// What: who speaks when, with the models in the app only. FluidAudio's downloads are switched off. It gets samples,
/// never a file. The models leave the memory at the end. A cancel ends it after the current batch; joining the voices
/// at the end is one step and is finished first.
/// Test: `FluidSpeakerSourceTests`; real voices and the time for an hour need a real device.
@available(iOS 26, *)
struct FluidSpeakerSource: SpeakerSource {
    let models: SpeakerModels

    /// Windows of 10 seconds in one call of a model. FluidAudio's 32 need about 400 MB, 8 about 100 MB.
    static let config: OfflineDiarizerConfig = {
        var config = OfflineDiarizerConfig()
        config.segmentation.batchSize = 8
        config.embedding.batchSize = 8
        return config
    }()

    init(models: SpeakerModels = SpeakerModels()) {
        self.models = models
        ModelHub.offlineMode = true
    }

    func segments(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [SpeakerSegment] {
        let sound = try WaveSamples(file)
        let manager = OfflineDiarizerManager(config: Self.config)
        // Always before `prepare`, which looks for models itself when it has none.
        manager.initialize(models: try models.load())
        do {
            let voices = try await manager.prepare(audioSource: sound) { done, all in
                progress(min(1, Double(done) / Double(max(1, all))))
            }
            try Task.checkCancellation()
            let result = try manager.cluster(voices)
            try Task.checkCancellation()
            return result.segments.map {
                SpeakerSegment(speaker: $0.speakerId, start: Double($0.startTimeSeconds), end: Double($0.endTimeSeconds))
            }
        } catch OfflineDiarizationError.noSpeechDetected {
            return []
        }
    }
}

/// Why: a meeting can be hundreds of megabytes long, and the device can be locked while it is read.
/// What: reads only the samples that are asked for, from a file of `MeetingAudio`, which stays open. Any other
/// format is an error. Two tasks may read at the same time.
/// Test: `WaveSamplesTests`
struct WaveSamples: AudioSampleSource {
    private let handle: FileHandle
    let sampleCount: Int

    init(_ file: URL) throws {
        handle = try FileHandle(forReadingFrom: file)
        let bytes = Int(try handle.seekToEnd()) - WaveFile.headerBytes
        try handle.seek(toOffset: 0)
        guard bytes > 0, try handle.read(upToCount: WaveFile.headerBytes) == WaveFile.header(dataBytes: bytes) else {
            throw TranscriptError.noSound
        }
        sampleCount = bytes / WaveFile.bytesPerFrame
    }

    /// Writes fewer than `count` at the end of the file, as FluidAudio's own sources do.
    func copySamples(into destination: UnsafeMutablePointer<Float>, offset: Int, count: Int) throws {
        let first = max(0, offset)
        let wanted = min(count, sampleCount - first)
        guard wanted > 0 else { return }
        var samples = [Int16](repeating: 0, count: wanted)
        try samples.withUnsafeMutableBytes { buffer in
            guard let start = buffer.baseAddress else { return }
            var done = 0
            while done < buffer.count {
                let place = WaveFile.headerBytes + first * WaveFile.bytesPerFrame + done
                let part = pread(handle.fileDescriptor, start + done, buffer.count - done, off_t(place))
                if part < 0, errno == EINTR { continue }
                guard part > 0 else { throw POSIXError(part < 0 ? POSIXErrorCode(rawValue: errno) ?? .EIO : .EIO) }
                done += part
            }
        }
        for (index, sample) in samples.enumerated() { destination[index] = Float(Int16(littleEndian: sample)) / 32_768 }
    }
}
