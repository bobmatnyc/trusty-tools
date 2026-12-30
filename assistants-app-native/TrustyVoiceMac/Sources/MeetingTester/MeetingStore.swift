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
/// What: one directory for each recording, with a file for each track and `about.json`. Only the user can read them,
/// and all are excluded from the backup. `about.json` has no `end` until the recording is closed.
/// Test: `MeetingStoreTests`
struct MeetingStore: Sendable {
    private static let about = "about.json"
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

    /// At the start of the app, while nothing is recorded: closes what a crash left open. It deletes nothing. One
    /// that fails does not keep the others open; the first error comes back.
    func recover() -> (found: Int, error: (any Error)?) {
        var found = 0, failure: (any Error)?
        do {
            for meeting in try list() {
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

    /// The sound of one recording, after the user's answer. Returns only when all is gone.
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
