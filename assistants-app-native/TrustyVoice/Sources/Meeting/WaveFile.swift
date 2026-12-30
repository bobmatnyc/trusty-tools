import Foundation

/// The files of a meeting as the writer sees them, so that a test can refuse each call.
protocol ChunkFile: AnyObject {
    /// Appends sound at the end.
    func append(_ data: Data) throws
    /// Makes the header count `dataBytes` of sound and puts everything on the disk.
    func save(dataBytes: Int) throws
    /// Cuts what follows `dataBytes` of sound, saves and closes. Closes in any case.
    func finish(dataBytes: Int) throws
}

/// Why: uncompressed sound needs no encoder that could hold back data, and only the two lengths in the header
/// can be wrong after a crash.
/// What: one WAV file, 16 kHz mono with 16 bits, which is 32 000 bytes a second.
/// Test: `MeetingWriterTests`, `anUnfinishedRecordingIsClosedAndPlayable`
final class WaveFile: ChunkFile {
    static let headerBytes = 44
    static let sampleRate = 16_000
    static let bytesPerFrame = 2
    private let handle: FileHandle

    /// Creates the file and opens it in one call: with its protection class, a file that is closed while the
    /// phone is locked cannot be opened again. The class comes from the directory.
    /// What the file got is read back; the simulator has no protection classes, so only a device enforces it.
    init(creating url: URL, isEnforced: Bool = WaveFile.hasProtection,
         protection: (URL) throws -> URLFileProtection? = { try WaveFile.protection(of: $0) }) throws {
        let descriptor = url.withUnsafeFileSystemRepresentation { path -> Int32 in
            guard let path else { return -EINVAL }
            let descriptor = open(path, O_RDWR | O_CREAT | O_EXCL, 0o600)
            return descriptor >= 0 ? descriptor : -errno
        }
        guard descriptor >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: -descriptor) ?? .EIO) }
        handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        // Before any sound is in it.
        if isEnforced, try protection(url) != .completeUnlessOpen { throw NotProtected() }
        try handle.write(contentsOf: Self.header(dataBytes: 0))
    }

    struct NotProtected: LocalizedError {
        var errorDescription: String? { "iOS did not protect the file as intended." }
    }

    // The Mac app shares this file, and macOS does not protect files by class.
    #if targetEnvironment(simulator) || os(macOS)
    static let hasProtection = false
    #else
    static let hasProtection = true
    #endif

    static func protection(of url: URL) throws -> URLFileProtection? {
        try url.resourceValues(forKeys: [.fileProtectionKey]).fileProtection
    }

    private init(existing url: URL) throws { handle = try FileHandle(forUpdating: url) }

    /// Makes the header of a file from a crashed run true again. Returns false when it holds no sound.
    /// A file with a true header is only read.
    static func repair(_ url: URL) throws -> Bool {
        let reader = try FileHandle(forReadingFrom: url)
        let sound = Int(try reader.seekToEnd()) - headerBytes
        try reader.seek(toOffset: 0)
        let header = try reader.read(upToCount: headerBytes)
        try reader.close()
        let whole = max(0, sound) / bytesPerFrame * bytesPerFrame
        guard whole > 0 else { return false }
        if whole != sound || header != Self.header(dataBytes: whole) {
            try WaveFile(existing: url).finish(dataBytes: whole)
        }
        return true
    }

    func append(_ data: Data) throws { try handle.write(contentsOf: data) }

    func save(dataBytes: Int) throws {
        try handle.seek(toOffset: 0)
        try handle.write(contentsOf: Self.header(dataBytes: dataBytes))
        try handle.synchronize()
        try handle.seekToEnd()
    }

    func finish(dataBytes: Int) throws {
        do {
            try handle.truncate(atOffset: UInt64(Self.headerBytes + dataBytes))
            try save(dataBytes: dataBytes)
        } catch {
            // The first error is the one to report.
            try? handle.close()
            throw error
        }
        try handle.close()
    }

    static func header(dataBytes: Int) -> Data {
        var data = Data()
        func number(_ value: Int, bytes: Int) {
            for shift in 0..<bytes { data.append(UInt8(truncatingIfNeeded: value >> (8 * shift))) }
        }
        data.append(contentsOf: "RIFF".utf8)
        number(headerBytes - 8 + dataBytes, bytes: 4)
        data.append(contentsOf: "WAVEfmt ".utf8)
        number(16, bytes: 4)
        number(1, bytes: 2) // PCM
        number(1, bytes: 2) // mono
        number(sampleRate, bytes: 4)
        number(sampleRate * bytesPerFrame, bytes: 4)
        number(bytesPerFrame, bytes: 2)
        number(8 * bytesPerFrame, bytes: 2)
        data.append(contentsOf: "data".utf8)
        number(dataBytes, bytes: 4)
        return data
    }

    static func pcm(_ samples: some Collection<Float>) -> Data {
        var data = Data(capacity: samples.count * bytesPerFrame)
        for sample in samples {
            let value = sample.isNaN ? 0 : Int16(max(-1, min(1, sample)) * 32_767)
            data.append(UInt8(truncatingIfNeeded: value))
            data.append(UInt8(truncatingIfNeeded: value >> 8))
        }
        return data
    }
}
