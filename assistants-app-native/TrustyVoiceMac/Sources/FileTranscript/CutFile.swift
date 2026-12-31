import AVFoundation
import Foundation

/// Why: where an MPEG-4 or CAF file is cut off, Core Audio refuses it or leaves out up to two seconds.
/// AVFoundation reads ahead into the part that is missing, and then throws away sound that it has already read:
/// three to nine seconds, a different number each time.
/// What: finds the last packet that is complete in the file, and makes a copy that has zeros for the missing part.
/// Reading that copy up to that packet meets no end of file and gives all sound, each time the same.
/// Test: `allSoundBeforeTheCutIsRead`, `aCutFileIsCheckedBeforeItIsCopied`, `aPlaceThatNoFileCanHaveIsDamage`
struct CutFile {
    /// Where the last complete packet ends, on the time line of the sound.
    let end: CMTime
    /// The length that the file states.
    let statedSeconds: Double
    /// What is there of the file.
    let bytes: Int64
    private let original: URL
    private let wholeBytes: Int64

    /// Nil for a complete file, a file without any complete packet, and a format whose index names no places, like MP3.
    init?(_ url: URL) async {
        guard let handle = try? FileHandle(forReadingFrom: url), let size = try? handle.seekToEnd() else { return nil }
        try? handle.close()
        let asset = AVURLAsset(url: url)
        // A track does not keep its asset.
        defer { withExtendedLifetime(asset) {} }
        guard let length = try? await asset.load(.duration), length.seconds.isFinite,
              let track = try? await asset.loadTracks(withMediaType: .audio).first,
              let hasCursors = try? await track.load(.canProvideSampleCursors), hasCursors,
              let segments = try? await track.load(.segments),
              let last = track.makeSampleCursorAtLastSampleInDecodeOrder(),
              // A movie can keep its sound in another file.
              last.currentChunkStorageURL.map({ $0.resolvingSymlinksInPath() == url.resolvingSymlinksInPath() }) ?? true,
              let whole = Self.end(of: last), whole > Int64(size),
              var found = track.makeSampleCursorAtFirstSampleInDecodeOrder() else { return nil }
        func isThere(_ cursor: AVSampleCursor) -> Bool { Self.end(of: cursor).map { $0 <= Int64(size) } ?? false }
        guard isThere(found) else { return nil }
        // Halves the step each time, because three hours have half a million packets.
        var step: Int64 = 1 << 32
        while step > 0 {
            if let next = found.copy() as? AVSampleCursor, next.stepInDecodeOrder(byCount: step) == step, isThere(next) { found = next }
            step /= 2
        }
        // The first packets of AAC come before the first sound.
        let start = found.presentationTimeStamp
        guard let part = segments.last(where: { !$0.isEmpty && $0.timeMapping.source.start <= start })?.timeMapping else { return nil }
        end = start + found.currentSampleDuration - part.source.start + part.target.start
        guard end.isNumeric, end > .zero else { return nil }
        statedSeconds = length.seconds
        bytes = Int64(size)
        original = url
        wholeBytes = whole
    }

    /// Nil when the file names no place, or in a damaged index one that no file can have.
    private static func end(of cursor: AVSampleCursor) -> Int64? {
        let place = cursor.currentSampleStorageRange
        guard place.offset >= 0, place.length >= 0 else { return nil }
        let (end, isTooFar) = place.offset.addingReportingOverflow(place.length)
        return isTooFar ? nil : end
    }

    /// The zeros take no space on the disk. Only the owner can read the copy; whoever asks for it removes it.
    func fill(_ copy: URL) throws {
        let from = try FileHandle(forReadingFrom: original)
        defer { try? from.close() }
        guard FileManager.default.createFile(atPath: copy.path(percentEncoded: false), contents: nil,
                                             attributes: [.posixPermissions: 0o600]) else { throw CocoaError(.fileWriteUnknown) }
        let to = try FileHandle(forWritingTo: copy)
        defer { try? to.close() }
        // First, because a damaged index can name a size that macOS does not allow.
        try to.truncate(atOffset: UInt64(wholeBytes))
        try to.seek(toOffset: 0)
        var isDone = false
        while !isDone {
            try Task.checkCancellation()
            try autoreleasepool {
                let part = try from.read(upToCount: 1 << 20) ?? Data()
                isDone = part.isEmpty
                try to.write(contentsOf: part)
            }
        }
    }
}
