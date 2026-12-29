import Foundation

/// Why: the last pass needs all sound, and two hours are 461 MB, too much for the memory of a phone.
/// What: a file without a name. It is deleted as soon as it is open, so nobody else finds it, and the system frees it
/// with the last use or a crash. The microphone never waits: the stream keeps the sound until it is written here.
/// Test: `RollingSoundTests`
actor RollingSound {
    private let file: FileHandle
    /// Samples written.
    private(set) var count = 0
    private(set) var isEnded = false
    private var fault: (any Error)?
    private var waiting: (count: Int, go: CheckedContinuation<Void, Never>)?

    /// For a test, a file of its own.
    init(file: sending FileHandle) { self.file = file }

    /// Fails when the file cannot lose its name: sound must never stay on the disk.
    init(in folder: URL = FileManager.default.temporaryDirectory,
         delete: (URL) throws -> Void = { try FileManager.default.removeItem(at: $0) }) throws {
        let place = folder.appending(path: "RollingSound-\(UUID().uuidString)")
        var attributes: [FileAttributeKey: Any] = [.posixPermissions: 0o600]
        #if os(iOS)
        // Readable while the device is locked, or a recording could not go on.
        attributes[.protectionKey] = FileProtectionType.completeUntilFirstUserAuthentication
        #endif
        guard FileManager.default.createFile(atPath: place.path, contents: nil, attributes: attributes) else {
            throw CocoaError(.fileWriteUnknown)
        }
        let opened: FileHandle
        do {
            opened = try FileHandle(forUpdating: place)
        } catch {
            try? delete(place)
            throw error
        }
        try delete(place)
        file = opened
    }

    /// Returns when the stream ends. What the stream still holds after a cancel is written too. After a failed write, which
    /// `failed` tells, it goes on reading and keeps nothing: a stream that nobody reads collects the sound in memory.
    func take(_ audio: AsyncStream<[Float]>, failed: @Sendable (any Error) async -> Void = { _ in }) async {
        do {
            for await samples in audio {
                try file.seekToEnd()
                try file.write(contentsOf: samples.withUnsafeBytes { Data($0) })
                count += samples.count
                wake()
            }
            finish(nil)
        } catch {
            finish(error)
            await failed(error)
            for await _ in audio {}
        }
    }

    private func finish(_ error: (any Error)?) {
        fault = error
        isEnded = true
        wake()
    }

    /// Returns when there are so many samples, or no more come. For one caller at a time.
    func wait(for wanted: Int) async throws -> (count: Int, isEnded: Bool) {
        if count < wanted, !isEnded { await withCheckedContinuation { waiting = (wanted, $0) } }
        if let fault { throw fault }
        return (count, isEnded)
    }

    private func wake() {
        guard let waiting, isEnded || count >= waiting.count else { return }
        self.waiting = nil
        waiting.go.resume()
    }

    func samples(_ range: Range<Int>) throws -> [Float] {
        let size = MemoryLayout<Float>.size
        try file.seek(toOffset: UInt64(range.lowerBound * size))
        guard let data = try file.read(upToCount: range.count * size), data.count == range.count * size else {
            throw CocoaError(.fileReadCorruptFile)
        }
        return data.withUnsafeBytes { bytes in
            [Float](unsafeUninitializedCapacity: range.count) { buffer, filled in
                UnsafeMutableRawBufferPointer(buffer).copyMemory(from: bytes)
                filled = range.count
            }
        }
    }
}
