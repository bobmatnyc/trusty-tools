import Foundation

/// Why: a crash or a kill may cost at most a few seconds, so sound goes to its file at once.
/// What: writes the sound of one recording into numbered files of limited length. Every two seconds the header
/// is made true and the file is put on the disk. After an error only `finish` may be called; it keeps what
/// was written before. One task owns it. Nothing is on the disk before the first sound, so that the owner can
/// make `id` known first.
/// Test: `MeetingWriterTests`
final class MeetingWriter {
    /// Five minutes are 9.6 MB: a damaged file costs little, and an hour has only twelve seams.
    static let framesPerFile = 300 * WaveFile.sampleRate
    static let framesPerSave = 2 * WaveFile.sampleRate

    /// The sound that is in the files.
    private(set) var frames = 0
    var id: Recording.ID { directory.lastPathComponent }
    private let store: MeetingStore
    private let directory: URL
    private let framesPerFile: Int
    private let create: (URL) throws -> any ChunkFile
    private var file: (any ChunkFile)?
    private var files = 0
    private var framesInFile = 0
    private var savedFrames = 0
    /// A file could not be created or closed, so the store must look at the recording again.
    private var damage: (any Error)?

    init(store: MeetingStore, framesPerFile: Int = MeetingWriter.framesPerFile,
         create: @escaping (URL) throws -> any ChunkFile = { try WaveFile(creating: $0) }) throws {
        self.store = store
        self.framesPerFile = framesPerFile
        self.create = create
        directory = try store.newDirectory()
    }

    func append(_ samples: [Float]) throws {
        var rest = samples[...]
        while !rest.isEmpty {
            let part = rest.prefix(framesPerFile - framesInFile)
            let file = try self.file ?? self.open()
            try file.append(WaveFile.pcm(part))
            framesInFile += part.count
            frames += part.count
            rest = rest.dropFirst(part.count)
            if framesInFile == framesPerFile {
                try closeFile()
            } else if framesInFile - savedFrames >= Self.framesPerSave {
                try save()
            }
        }
    }

    /// Puts everything so far on the disk, for a pause that may be long.
    func save() throws {
        guard let file, framesInFile > savedFrames else { return }
        try file.save(dataBytes: framesInFile * WaveFile.bytesPerFrame)
        savedFrames = framesInFile
    }

    /// Closes the recording. After an error it stays marked as unfinished, and the store closes it later.
    func finish() throws {
        try closeFile()
        if let damage { throw damage }
        // Without a file there is no directory either.
        guard files > 0 else { return }
        try store.finish(directory, files: files)
    }

    private func open() throws -> any ChunkFile {
        if files == 0 { try store.begin(directory) }
        let name = String(format: "%04d.wav", files + 1)
        let new: any ChunkFile
        do { new = try create(directory.appending(path: name)) } catch {
            damage = error
            throw error
        }
        files += 1
        framesInFile = 0
        savedFrames = 0
        file = new
        return new
    }

    private func closeFile() throws {
        guard let open = file else { return }
        let bytes = framesInFile * WaveFile.bytesPerFrame
        file = nil
        framesInFile = 0
        savedFrames = 0
        do { try open.finish(dataBytes: bytes) } catch {
            damage = error
            throw error
        }
    }
}
