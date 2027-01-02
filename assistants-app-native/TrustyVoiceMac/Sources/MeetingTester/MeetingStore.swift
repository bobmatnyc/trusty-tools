import Darwin
import FileTranscript
import Foundation

/// What is known about a recording besides its sound.
struct MeetingInfo: Codable, Equatable, Sendable {
    var app: String
    /// The tracks that are not pure silence.
    var heard: [MeetingTrack] = []
    /// Nil for a meeting in an app.
    var inPerson: Bool?
    /// Nil while it runs, and after a crash.
    var end: MeetingEnd?
}

public struct SavedMeeting: Identifiable, Equatable, Sendable {
    /// The name of its directory: the start in milliseconds since 1970.
    public let id: String
    public let date: Date
    public let app: String
    public let seconds: Double
    public let end: MeetingEnd?
    public let inPerson: Bool
    /// Tracks that are nothing but silence.
    public let missing: [MeetingTrack]
    let directory: URL
    /// Those with sound data.
    let tracks: [URL]
}

/// Why: a meeting holds other people's voices, so its files stay on this Mac until the user deletes them.
/// What: one directory for each recording, with a file for each track, `about.json` and, once it is made, the text. Only
/// the user can read them, all are excluded from the backup, and all go together. `about.json` has no `end` until the recording is closed.
/// Test: `MeetingStoreTests`
struct MeetingStore: Sendable {
    private static let about = "about.json"
    private static let text = "transcript.json"
    /// The text until it is complete. It never counts.
    private static let newText = "transcript-new.json"
    /// One text. Three hours of normal speech, about 30,000 words, need less than 1 MB. If two people speak without a pause,
    /// twice as fast, and every word is a turn of its own, it is about 15 MB.
    static let maximumTextBytes = 20_000_000
    let root: URL

    static let live = MeetingStore(root: .applicationSupportDirectory.appending(path: "io.trusty.voice.mac/Meetings",
                                                                                directoryHint: .isDirectory))

    static func file(_ track: MeetingTrack, in directory: URL) -> URL { directory.appending(path: "\(track.rawValue).wav") }
    func begin(app: String, at date: Date, inPerson: Bool = false) throws -> URL {
        let files = FileManager.default, onlyUser: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        try files.createDirectory(at: root, withIntermediateDirectories: true, attributes: onlyUser)
        try files.setAttributes(onlyUser, ofItemAtPath: root.path(percentEncoded: false))
        try excludeFromBackup(root)
        var id = Int(date.timeIntervalSince1970 * 1_000)
        while files.fileExists(atPath: self.directory(id).path(percentEncoded: false)) { id += 1 }
        let directory = self.directory(id)
        try files.createDirectory(at: directory, withIntermediateDirectories: false, attributes: onlyUser)
        do {
            try excludeFromBackup(directory)
            try write(MeetingInfo(app: app, inPerson: inPerson ? true : nil), in: directory)
        } catch {
            try? files.removeItem(at: directory)
            throw error
        }
        return directory
    }

    func update(_ directory: URL, _ change: (inout MeetingInfo) -> Void) throws {
        var info = try self.info(in: directory)
        change(&info)
        try write(info, in: directory)
    }

    /// The newest first. One that cannot be read is listed too, so that it can be deleted.
    func list() throws -> [SavedMeeting] {
        guard FileManager.default.fileExists(atPath: root.path(percentEncoded: false)) else { return [] }
        return try FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil).compactMap { directory -> SavedMeeting? in
            guard let start = Int(directory.lastPathComponent) else { return nil }
            let info = try? self.info(in: directory)
            let sizes = MeetingTrack.allCases.map { (Self.file($0, in: directory), Self.soundBytes(Self.file($0, in: directory))) }
            return SavedMeeting(
                id: directory.lastPathComponent, date: Date(timeIntervalSince1970: Double(start) / 1_000),
                app: info?.app ?? "Unknown app",
                seconds: Double((sizes.map { $0.1 }.max() ?? 0) / WaveFile.bytesPerFrame) / Double(WaveFile.sampleRate),
                end: info?.end, inPerson: info?.inPerson == true,
                missing: info.map { info in (info.inPerson == true ? [.me] : MeetingTrack.allCases).filter { !info.heard.contains($0) } } ?? [],
                directory: directory, tracks: sizes.filter { $0.1 > 0 }.map { $0.0 })
        }
        .sorted { $0.date > $1.date }
    }

    /// At the start of the app, while nothing is recorded: closes what a crash left open. It deletes no sound. One
    /// that fails does not keep the others open; the first error comes back.
    func recover() -> (found: Int, error: (any Error)?) {
        var found = 0, failure: (any Error)?
        do {
            for meeting in try list() {
                // Half a text at most.
                try? FileManager.default.removeItem(at: meeting.directory.appending(path: Self.newText))
                guard meeting.end == nil else { continue }
                do {
                    for track in meeting.tracks { _ = try WaveFile.repair(track) }
                    // Without its description the recording is still worth keeping.
                    var info = (try? self.info(in: meeting.directory)) ?? MeetingInfo(app: meeting.app, heard: MeetingTrack.allCases)
                    info.end = .interrupted
                    try write(info, in: meeting.directory)
                    if !meeting.tracks.isEmpty { found += 1 }
                } catch { failure = failure ?? error }
            }
        } catch { failure = error }
        return (found, failure)
    }

    // MARK: Text

    /// Replaces the text of a recording in one step. After an error or a crash the one from before is there, or none. It
    /// fails without the directory, so a text never comes back after its recording was deleted.
    func save(_ transcript: FileTranscript, of id: SavedMeeting.ID) throws {
        let data = try transcript.saved(of: id), files = FileManager.default
        let directory = root.appending(path: id, directoryHint: .isDirectory)
        let new = directory.appending(path: Self.newText), path = new.path(percentEncoded: false)
        // It could not be read again.
        guard data.count <= Self.maximumTextBytes else { throw CocoaError(.fileWriteUnknown) }
        do {
            try? files.removeItem(at: new)
            guard files.createFile(atPath: path, contents: nil, attributes: [.posixPermissions: 0o600]) else {
                throw CocoaError(.fileWriteUnknown)
            }
            let handle = try FileHandle(forWritingTo: new)
            defer { try? handle.close() }
            try handle.write(contentsOf: data)
            // The data reaches the disk before the rename, so a power cut cannot leave an empty file under the real name.
            try handle.synchronize()
            guard rename(path, textFile(id).path(percentEncoded: false)) == 0 else {
                throw CocoaError(.fileWriteUnknown)
            }
        } catch {
            try? files.removeItem(at: new)
            throw error
        }
    }

    func hasText(_ id: SavedMeeting.ID) -> Bool { FileManager.default.fileExists(atPath: textFile(id).path(percentEncoded: false)) }

    /// Nil when there is none, or when it cannot be read or belongs to another recording. It changes nothing.
    func text(of id: SavedMeeting.ID) -> FileTranscript? {
        textData(id).flatMap { FileTranscript(saved: $0, of: id) }
    }

    /// Only a regular file in the directory itself, up to the limit. A link is not followed, also not in the place of the
    /// directory. The app waits for this, so a named pipe must not hold it: `O_NONBLOCK`.
    private func textData(_ id: SavedMeeting.ID) -> Data? {
        // A slash at the end would follow a link.
        let directory = open(root.appending(path: id, directoryHint: .notDirectory).path(percentEncoded: false),
                             O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard directory >= 0 else { return nil }
        defer { close(directory) }
        let file = openat(directory, Self.text, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard file >= 0 else { return nil }
        let handle = FileHandle(fileDescriptor: file, closeOnDealloc: false)
        defer { try? handle.close() }
        var about = stat()
        guard fstat(file, &about) == 0, about.st_mode & S_IFMT == S_IFREG else { return nil }
        // Not the size from `fstat`: the file could grow meanwhile.
        guard let data = try? handle.read(upToCount: Self.maximumTextBytes + 1), data.count <= Self.maximumTextBytes else { return nil }
        return data
    }

    private func textFile(_ id: SavedMeeting.ID) -> URL {
        root.appending(path: id, directoryHint: .isDirectory).appending(path: Self.text)
    }

    /// The sound of one recording and its text, after the user's answer. Returns only when all is gone.
    func delete(_ directory: URL) throws {
        try FileManager.default.removeItem(at: directory)
        if FileManager.default.fileExists(atPath: directory.path(percentEncoded: false)) { throw CocoaError(.fileWriteUnknown) }
    }

    private func directory(_ id: Int) -> URL { root.appending(path: String(id), directoryHint: .isDirectory) }

    private static func soundBytes(_ file: URL) -> Int {
        // Not from the URL, which can remember an old size.
        let size = try? FileManager.default.attributesOfItem(atPath: file.path(percentEncoded: false))[.size] as? Int
        return max(0, (size ?? 0) - WaveFile.headerBytes)
    }

    private func info(in directory: URL) throws -> MeetingInfo {
        try JSONDecoder().decode(MeetingInfo.self, from: Data(contentsOf: directory.appending(path: Self.about)))
    }

    private func write(_ info: MeetingInfo, in directory: URL) throws {
        let file = directory.appending(path: Self.about)
        try JSONEncoder().encode(info).write(to: file, options: .atomic)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path(percentEncoded: false))
    }

    private func excludeFromBackup(_ url: URL) throws {
        var url = url, values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
    }
}
