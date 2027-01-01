import Foundation

/// One meeting on the phone.
struct Recording: Identifiable, Equatable {
    /// The name of its directory: the start in milliseconds since 1970.
    let id: String
    let directory: URL
    let date: Date
    /// In playing order.
    let chunks: [URL]
    let bytes: Int
    /// It was not closed properly.
    let isUnfinished: Bool
    /// Its files could not be listed, so only its date is known. It can still be deleted.
    var isUnreadable = false

    var seconds: Double {
        let sound = max(0, bytes - chunks.count * WaveFile.headerBytes)
        return Double(sound / WaveFile.bytesPerFrame) / Double(WaveFile.sampleRate)
    }
}

/// Why: a meeting holds other people's voices, so its files stay on this phone until the user deletes them.
/// What: one directory for each recording, below Application Support, which the Files app does not show. All are
/// excluded from backup. `completeUnlessOpen` is the strongest protection class that still lets the app create
/// and write a file while the phone is locked. A marker file shows that a recording is not closed yet.
/// It reads no file dates and no free space, which the privacy manifest would have to name.
/// Test: `MeetingStoreTests`; the protection class needs a real device.
struct MeetingStore: Sendable {
    static let protection = FileProtectionType.completeUnlessOpen
    private static let marker = "unfinished"
    private static let count = "file-count"
    /// A new wording needs a new name, so that the user confirms it again.
    private static let confirmation = "notice-1-confirmed"

    let root: URL
    /// Tests replace it.
    var remove: @Sendable (URL) throws -> Void = { try FileManager.default.removeItem(at: $0) }

    init(root: URL = .applicationSupportDirectory.appending(path: "Meetings", directoryHint: .isDirectory)) {
        self.root = root
    }

    // MARK: Notice

    /// False in doubt, so that the user is asked again.
    var isNoticeConfirmed: Bool { (try? exists(root.appending(path: Self.confirmation))) == true }

    func confirmNotice() throws {
        try prepareRoot()
        try Data().write(to: root.appending(path: Self.confirmation))
    }

    // MARK: Recording

    /// A free name for a new recording. Nothing is on the disk yet, so its id can be known before it can be listed.
    func newDirectory(at date: Date = .now) throws -> URL {
        var start = Int(date.timeIntervalSince1970 * 1_000)
        while try exists(root.appending(path: String(start))) { start += 1 }
        return root.appending(path: String(start), directoryHint: .isDirectory)
    }

    /// Both in one step, for tests.
    func begin(at date: Date = .now) throws -> URL {
        let directory = try newDirectory(at: date)
        try begin(directory)
        return directory
    }

    /// Creates the directory of a new recording, marked as unfinished.
    func begin(_ directory: URL) throws {
        try prepareRoot()
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.protectionKey: Self.protection])
        do {
            try excludeFromBackup(directory)
            try Data().write(to: directory.appending(path: Self.marker))
        } catch {
            // It holds no sound yet. The first error is the one to report.
            try? remove(directory)
            throw error
        }
    }

    /// Marks a recording as closed, or removes it when it holds no sound. `files` is how many files the writer
    /// made; after a crash nobody knows it.
    func finish(_ directory: URL, files: Int? = nil) throws {
        guard try !chunks(in: directory).isEmpty else { return try remove(directory) }
        // Without the count only a lost end stays unnoticed, so a failure must not keep the recording open.
        if let files { try? Data(String(files).utf8).write(to: directory.appending(path: Self.count), options: .atomic) }
        try remove(directory.appending(path: Self.marker))
    }

    /// How many files a closed recording had. Nil when it is not known: it is older than the count, or a crash
    /// ended it. Throws when the count cannot be read.
    static func fileCount(in directory: URL) throws -> Int? {
        do { return Int(String(decoding: try Data(contentsOf: directory.appending(path: count)), as: UTF8.self)) }
        catch let error as CocoaError where isMissing(error) { return nil }
    }

    // MARK: List

    /// All recordings, the newest first. Empty only when nothing was ever stored; a failure is an error.
    func list() throws -> [Recording] {
        let directories: [URL]
        do {
            directories = try FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)
        } catch let error as CocoaError where Self.isMissing(error) { return [] }
        return directories.compactMap { directory -> Recording? in
            guard let start = Int(directory.lastPathComponent) else { return nil }
            return recording(in: directory, date: Date(timeIntervalSince1970: Double(start) / 1_000))
        }
        .sorted { $0.date > $1.date }
    }

    /// One that cannot be read is listed as such, and does not hide the others.
    private func recording(in directory: URL, date: Date) -> Recording {
        let id = directory.lastPathComponent
        do {
            let files = try chunks(in: directory)
            var bytes = 0
            for file in files {
                guard let size = try file.resourceValues(forKeys: [.fileSizeKey]).fileSize else {
                    throw CocoaError(.fileReadUnknown)
                }
                bytes += size
            }
            return Recording(id: id, directory: directory, date: date, chunks: files, bytes: bytes,
                             isUnfinished: try exists(directory.appending(path: Self.marker)))
        } catch {
            return Recording(id: id, directory: directory, date: date, chunks: [], bytes: 0,
                             isUnfinished: false, isUnreadable: true)
        }
    }

    /// Closes what a crash or a kill left open. Call it only while nothing is being recorded, and not on the
    /// main actor: it waits for the disk. One recording that cannot be closed does not keep the others open;
    /// the first error comes back.
    func recover() -> (closed: Int, error: (any Error)?) {
        var closed = 0
        var failure: (any Error)?
        do {
            for recording in try list() where recording.isUnfinished {
                do {
                    var hasSound = false
                    for chunk in recording.chunks {
                        if try WaveFile.repair(chunk) { hasSound = true } else { try remove(chunk) }
                    }
                    try finish(recording.directory)
                    if hasSound { closed += 1 }
                } catch { failure = failure ?? error }
            }
        } catch { failure = error }
        return (closed, failure)
    }

    /// Removes all files of a recording. Returns only when they are gone.
    func delete(_ recording: Recording) throws {
        try remove(recording.directory)
        guard try !exists(recording.directory) else { throw CocoaError(.fileWriteUnknown) }
    }

    // MARK: Files

    private func chunks(in directory: URL) throws -> [URL] {
        try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: [.fileSizeKey])
            .filter { $0.pathExtension == "wav" }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }
    }

    private func prepareRoot() throws {
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.protectionKey: Self.protection], ofItemAtPath: root.path(percentEncoded: false))
        try excludeFromBackup(root)
    }

    private func excludeFromBackup(_ url: URL) throws {
        var url = url, values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
    }

    /// Throws when the system cannot tell.
    private func exists(_ url: URL) throws -> Bool {
        do { return try url.checkResourceIsReachable() } catch let error as CocoaError where Self.isMissing(error) { return false }
    }

    private static func isMissing(_ error: CocoaError) -> Bool {
        error.code == .fileReadNoSuchFile || error.code == .fileNoSuchFile
    }
}
