import Foundation

/// Why: speakers can only be told apart over the whole meeting, but a recording is many files.
/// What: one temporary WAV file with the whole recording, in the format of the recordings and with their
/// protection class. Sound is copied in small parts. A missing or damaged part becomes silence of the same
/// length, so that every time after it stays correct, and is reported. The file is removed when `body` ends in
/// any way; `removeLeftovers` removes what a crash left. The recording is only read.
/// Test: `MeetingAudioTests`; the protection class needs a real device.
struct MeetingAudio: Sendable {
    /// 32 seconds of sound.
    private static let partBytes = 1 << 20
    /// The lengths in a WAV header have 32 bits.
    private static let mostBytes = Int(UInt32.max) - WaveFile.headerBytes

    /// Below the directory of the recordings, which is outside the backup. The list of recordings skips its name.
    let directory: URL
    var framesPerFile = MeetingWriter.framesPerFile
    /// Tests replace it.
    var remove: @Sendable (URL) throws -> Void = { try FileManager.default.removeItem(at: $0) }

    init(store: MeetingStore) { directory = store.root.appending(path: "transcript-work", directoryHint: .isDirectory) }

    /// Call it at the start of the app, before the first transcript.
    func removeLeftovers() throws {
        do { try remove(directory) } catch let error as CocoaError where [.fileNoSuchFile, .fileReadNoSuchFile].contains(error.code) {}
    }

    /// Not on the main actor: it waits for the disk.
    nonisolated func withWholeFile<Value: Sendable>(
        of recording: Recording, progress: @Sendable (Double) -> Void,
        body: (URL, [AudioGap]) async throws -> Value
    ) async throws -> Value {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.protectionKey: MeetingStore.protection])
        let url = directory.appending(path: "\(UUID().uuidString).wav")
        let value: Value
        do {
            let gaps = try join(recording, into: url, progress: progress)
            value = try await body(url, gaps)
        } catch {
            // The first error is the one to report. The next start of the app tries again.
            try? remove(url)
            throw error
        }
        try remove(url)
        return value
    }

    private func join(_ recording: Recording, into url: URL, progress: (Double) -> Void) throws -> [AudioGap] {
        var chunks: [Int: URL] = [:]
        for chunk in recording.chunks {
            if let number = Int(chunk.deletingPathExtension().lastPathComponent), number > 0 { chunks[number] = chunk }
        }
        guard let last = chunks.keys.max() else { throw TranscriptError.noSound }
        let bytesPerFile = framesPerFile * WaveFile.bytesPerFrame
        guard last <= Self.mostBytes / bytesPerFile else { throw TranscriptError.tooLong }
        // Files are missing after the last one that is there.
        let isCut = try fileCount(of: recording).map { $0 > last } ?? false
        // It creates the file with its protection class, and throws when it did not get it.
        let whole = try WaveFile(creating: url)
        var gaps: [AudioGap] = []
        var sound = 0
        for number in 1...last {
            // Only the last file of the recording may be shorter than a full one.
            let isEnd = number == last && !isCut
            let (copied, isGood) = try chunks[number].map { try copy($0, into: whole, atMost: bytesPerFile) } ?? (0, false)
            sound += copied
            let start = (number - 1) * bytesPerFile + copied
            if !isEnd, copied < bytesPerFile {
                try addSilence(bytesPerFile - copied, to: whole)
                gaps.append(AudioGap(start: seconds(start), end: seconds(number * bytesPerFile)))
            } else if isEnd, !isGood {
                gaps.append(AudioGap(start: seconds(start), end: nil))
            }
            if number == last { try whole.finish(dataBytes: isEnd ? start : last * bytesPerFile) }
            progress(Double(number) / Double(last))
        }
        guard sound > 0 else { throw TranscriptError.noSound }
        if isCut { gaps.append(AudioGap(start: seconds(last * bytesPerFile), end: nil)) }
        return Self.merged(gaps)
    }

    /// Nil when nothing is known about the end, so nothing is claimed about it.
    private func fileCount(of recording: Recording) throws -> Int? {
        do { return try MeetingStore.fileCount(in: recording.directory) } catch where Self.isRefused(error) {
            throw TranscriptError.locked
        } catch { return nil }
    }

    /// Copies the sound that can be read. `isGood` is false when some of it is lost. An error means that the copy
    /// cannot go on: the task is cancelled, the disk is full or the device is locked.
    private func copy(_ chunk: URL, into whole: WaveFile, atMost limit: Int) throws -> (bytes: Int, isGood: Bool) {
        let reader: FileHandle
        do { reader = try FileHandle(forReadingFrom: chunk) } catch where Self.isRefused(error) {
            // A locked device, not a damaged file.
            throw TranscriptError.locked
        } catch { return (0, false) }
        defer { try? reader.close() }
        guard let header = try? reader.read(upToCount: WaveFile.headerBytes),
              let promised = Self.soundBytes(in: header) else { return (0, false) }
        var copied = 0
        var odd = Data()
        while copied < limit {
            try Task.checkCancellation()
            let isDone = try autoreleasepool { () -> Bool? in
                let part: Data?
                do { part = try reader.read(upToCount: Self.partBytes) } catch { return nil }
                guard let part, !part.isEmpty else { return true }
                var ready = (odd + part).prefix(limit - copied)
                let rest = ready.count % WaveFile.bytesPerFrame
                odd = Data(ready.suffix(rest))
                ready = ready.dropLast(rest)
                try whole.append(ready)
                copied += ready.count
                return false
            }
            guard let isDone else { return (copied, false) }
            if isDone { break }
        }
        // After a crash the header can promise less than there is. That sound is good.
        return (copied, copied >= promised)
    }

    private static func isRefused(_ error: any Error) -> Bool {
        if let error = error as? CocoaError, [.fileReadNoPermission, .fileWriteNoPermission].contains(error.code) { return true }
        let posix = (error as? POSIXError) ?? ((error as NSError).userInfo[NSUnderlyingErrorKey] as? POSIXError)
        return posix?.code == .EPERM || posix?.code == .EACCES
    }

    private func addSilence(_ bytes: Int, to whole: WaveFile) throws {
        var rest = bytes
        while rest > 0 {
            try Task.checkCancellation()
            let part = min(rest, Self.partBytes)
            try whole.append(Data(count: part))
            rest -= part
        }
    }

    /// The length in a header of this app. Nil when anything but the two lengths differs from it.
    private static func soundBytes(in header: Data) -> Int? {
        guard header.count == WaveFile.headerBytes else { return nil }
        let found = [UInt8](header), expected = [UInt8](WaveFile.header(dataBytes: 0))
        for index in found.indices where !(4..<8).contains(index) && !(40..<44).contains(index) {
            guard found[index] == expected[index] else { return nil }
        }
        return (0..<4).reduce(0) { $0 | Int(found[40 + $1]) << (8 * $1) }
    }

    /// Two lost files in a row are one gap.
    private static func merged(_ gaps: [AudioGap]) -> [AudioGap] {
        gaps.reduce(into: []) { all, gap in
            if let last = all.last, last.end == gap.start {
                all[all.count - 1] = AudioGap(start: last.start, end: gap.end)
            } else {
                all.append(gap)
            }
        }
    }

    private func seconds(_ bytes: Int) -> Double {
        Double(bytes / WaveFile.bytesPerFrame) / Double(WaveFile.sampleRate)
    }
}
