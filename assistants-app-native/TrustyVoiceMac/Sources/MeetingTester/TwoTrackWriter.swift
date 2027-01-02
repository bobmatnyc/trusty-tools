import AVFAudio
import Foundation

/// Why: two devices have two clocks. One runs a little faster, and each can stop or change in the middle.
/// What: each track becomes a WAV file, 16 kHz mono, in which the place of a sample is its time since the start on the
/// one clock of this Mac. A track that is more than `tolerance` late gets silence, and one that is as early loses
/// samples. So both tracks stay within twice the tolerance of each other for any length, as far as the times that Core
/// Audio gives are right. Every two seconds each file is complete on the disk.
/// A serial queue and not an actor, so that `finish` closes the files before it returns, also while the app is being quit.
/// Test: `TwoTrackWriterTests`
final class TwoTrackWriter: @unchecked Sendable {
    static let tolerance = 0.03
    /// Sound that comes later than this was missed; the track gets silence instead, so that it stays in time.
    static let patience = 2.0
    /// Below the smallest step of 16 bits.
    private static let silence: Float = 0.000_01
    private static let rate = Double(WaveFile.sampleRate)

    struct Report: Sendable {
        let seconds: Double
        let lastHeard: [MeetingTrack: Double]
        /// The last piece, also one of pure silence.
        let lastPiece: [MeetingTrack: Double]
        let hasFailed: Bool
    }
    private struct Lane {
        let file: any ChunkFile
        var resampler = SpeechResampler()
        var frames = 0
        var savedFrames = 0
        var lastHeard: Double?
        var lastPiece: Double?
    }

    let start: Double
    private let maximumFrames: Int
    private let heard: @Sendable ([MeetingTrack]) -> Void
    private var lanes: [MeetingTrack: Lane]
    private var hasFailed = false
    private var isFinished = false
    private let queue = DispatchQueue(label: "io.trusty.voice.mac.meeting.files", qos: .userInitiated)
    /// Pieces that wait for the disk, counted behind `lock`.
    private let lock = NSLock()
    private var waiting = 0

    /// `heard` gets the tracks with sound, each time there is one more.
    init(start: Double, maximumSeconds: Double, tracks: [MeetingTrack] = MeetingTrack.allCases, create: @Sendable (MeetingTrack) throws -> any ChunkFile,
         heard: @escaping @Sendable ([MeetingTrack]) -> Void) throws {
        self.start = start
        maximumFrames = Int(maximumSeconds * Self.rate)
        self.heard = heard
        var lanes: [MeetingTrack: Lane] = [:]
        for track in tracks { lanes[track] = Lane(file: try create(track)) }
        self.lanes = lanes
    }

    /// From the sound devices; returns at once. False when `limit` pieces wait already, and the piece is dropped.
    func add(_ sound: TimedSound, limit: Int) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard waiting < limit else { return false }
        waiting += 1
        queue.async { [self] in
            write(sound)
            lock.lock()
            waiting -= 1
            lock.unlock()
        }
        return true
    }

    func take(_ sound: TimedSound) { queue.sync { write(sound) } }

    private func write(_ sound: TimedSound) {
        guard !isFinished, !hasFailed, lanes[sound.track] != nil, sound.rate > 0, !sound.samples.isEmpty else { return }
        lanes[sound.track]?.lastPiece = sound.arrival - start
        let length = Double(sound.samples.count) / sound.rate
        // A device can give a wrong time, and that must not move the track by hours.
        let end = sound.start.flatMap { abs($0 + length - sound.arrival) < Self.patience ? $0 + length : nil } ?? sound.arrival
        guard end > start else { return }
        if sound.samples.contains(where: { abs($0) > Self.silence }) { hear(sound.track, end - start) }
        do {
            var samples = try resample(sound)
            let gap = frame(at: end) - (lanes[sound.track]?.frames ?? 0) - samples.count
            let allowed = Int(Self.tolerance * Self.rate)
            if gap > allowed {
                try addSilence(gap, to: sound.track)
            } else if gap < -allowed {
                samples.removeFirst(min(-gap, samples.count))
            }
            try write(WaveFile.pcm(samples.prefix(room(in: sound.track))), to: sound.track)
        } catch {
            hasFailed = true
        }
    }

    /// Also fills a track whose device sends nothing.
    func report(at now: Double) -> Report { queue.sync { look(at: now) } }

    /// The same, but the caller's thread does not wait.
    func laterReport(at now: Double) async -> Report {
        await withCheckedContinuation { done in queue.async { done.resume(returning: self.look(at: now)) } }
    }

    private func look(at now: Double) -> Report {
        do { try fill(to: frame(at: now - Self.patience)) } catch { hasFailed = true }
        return Report(seconds: min(max(0, now - start), Double(maximumFrames) / Self.rate),
                      lastHeard: lanes.compactMapValues(\.lastHeard), lastPiece: lanes.compactMapValues(\.lastPiece),
                      hasFailed: hasFailed)
    }

    /// Cuts what came after `now` and closes both files at the same length. False when a file could not be closed.
    func finish(at now: Double) -> Bool { queue.sync { close(at: now) } }

    /// No sound is taken afterwards.
    private func close(at now: Double) -> Bool {
        isFinished = true
        let last = frame(at: now)
        if !hasFailed { do { try fill(to: last) } catch { hasFailed = true } }
        var isClosed = true
        for lane in lanes.values {
            do { try lane.file.finish(dataBytes: min(lane.frames, last) * WaveFile.bytesPerFrame) } catch { isClosed = false }
        }
        return isClosed
    }

    /// The number of samples up to this time.
    private func frame(at time: Double) -> Int {
        Int((min(max(0, time - start), Double(maximumFrames) / Self.rate) * Self.rate).rounded())
    }

    private func room(in track: MeetingTrack) -> Int { max(0, maximumFrames - (lanes[track]?.frames ?? 0)) }

    private func hear(_ track: MeetingTrack, _ time: Double) {
        let isNew = lanes[track]?.lastHeard == nil
        lanes[track]?.lastHeard = time
        if isNew { heard(MeetingTrack.allCases.filter { lanes[$0]?.lastHeard != nil }) }
    }

    private func resample(_ sound: TimedSound) throws -> [Float] {
        let count = AVAudioFrameCount(sound.samples.count)
        guard let format = AVAudioFormat(standardFormatWithSampleRate: sound.rate, channels: 1),
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: count),
              let data = buffer.floatChannelData?[0] else { throw SpeechResampler.Failure.unsupportedFormat }
        buffer.frameLength = count
        for (index, sample) in sound.samples.enumerated() { data[index] = sample }
        guard var resampler = lanes[sound.track]?.resampler else { return [] }
        defer { lanes[sound.track]?.resampler = resampler }
        return try resampler.convert(buffer)
    }

    private func fill(to frame: Int) throws {
        for track in lanes.keys { try addSilence(frame - (lanes[track]?.frames ?? 0), to: track) }
    }

    /// In pieces, because a gap can be long.
    private func addSilence(_ frames: Int, to track: MeetingTrack) throws {
        var rest = min(frames, room(in: track))
        while rest > 0 {
            let part = min(rest, WaveFile.sampleRate)
            try write(Data(count: part * WaveFile.bytesPerFrame), to: track)
            rest -= part
        }
    }

    private func write(_ data: Data, to track: MeetingTrack) throws {
        guard !data.isEmpty, var lane = lanes[track] else { return }
        defer { lanes[track] = lane }
        try lane.file.append(data)
        lane.frames += data.count / WaveFile.bytesPerFrame
        guard lane.frames - lane.savedFrames >= 2 * WaveFile.sampleRate else { return }
        try lane.file.save(dataBytes: lane.frames * WaveFile.bytesPerFrame)
        lane.savedFrames = lane.frames
    }
}
