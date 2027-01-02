import Foundation
import os

/// Why: the preview needs the sound of both tracks with the times of the files, and nothing it does may hold up the files.
/// What: a second `TwoTrackWriter` with the same rules for rate, gaps and drift, but its "files" are streams for the loops.
/// The sound devices give each piece here after the recording has it; that never waits. What cannot be taken ends the
/// whole copy, because a missing piece would be a missing word that nobody sees.
/// Test: `MeetingCopyTests`
final class MeetingCopy: Sendable {
    struct Lost: Error {}

    /// One track as 16 kHz mono, each piece in its place.
    let sounds: [(track: MeetingTrack, sound: AsyncStream<[Float]>)]
    private let files: [MeetingTrack: StreamFile]
    private let writer: TwoTrackWriter
    private let isLost = OSAllocatedUnfairLock(initialState: false)

    /// `limit`: the pieces of a track that may wait for its loop, a minute or more.
    init(start: Double, maximumSeconds: Double, tracks: [MeetingTrack], limit: Int = 6_000) throws {
        var files: [MeetingTrack: StreamFile] = [:], sounds: [(track: MeetingTrack, sound: AsyncStream<[Float]>)] = []
        for track in tracks {
            let (sound, output) = AsyncStream.makeStream(of: [Float].self, bufferingPolicy: .bufferingOldest(limit))
            files[track] = StreamFile(output)
            sounds.append((track, sound))
        }
        let all = files
        self.files = files
        self.sounds = sounds
        writer = try TwoTrackWriter(start: start, maximumSeconds: maximumSeconds, tracks: tracks) { track in
            guard let file = all[track] else { throw Lost() }
            return file
        } heard: { _ in }
    }

    /// From the sound devices; returns at once. `limit` as for the recording.
    func add(_ sound: TimedSound, limit: Int) {
        if !writer.add(sound, limit: limit) { lose() }
    }

    private func lose() {
        isLost.withLock { $0 = true }
        close()
    }

    /// Once a second: fills a track whose device sends nothing. False when sound was lost.
    func follow(to now: Double) async -> Bool {
        let hasFailed = await writer.laterReport(at: now).hasFailed
        return !hasFailed && !isLost.withLock { $0 }
    }

    /// No sound is taken afterwards. It waits for nothing.
    func close() { files.values.forEach { $0.close() } }
}

/// The end of a track inside the app instead of on the disk.
private final class StreamFile: ChunkFile, Sendable {
    private let output: AsyncStream<[Float]>.Continuation

    init(_ output: AsyncStream<[Float]>.Continuation) { self.output = output }

    func append(_ data: Data) throws {
        let samples = data.withUnsafeBytes { bytes in
            stride(from: 0, to: bytes.count - 1, by: WaveFile.bytesPerFrame).map { place -> Float in
                Float(Int16(littleEndian: bytes.loadUnaligned(fromByteOffset: place, as: Int16.self))) / 32_767
            }
        }
        guard case .enqueued = output.yield(samples) else { throw MeetingCopy.Lost() }
    }
    func save(dataBytes: Int) throws {}
    func finish(dataBytes: Int) throws { close() }
    func close() { output.finish() }
}
