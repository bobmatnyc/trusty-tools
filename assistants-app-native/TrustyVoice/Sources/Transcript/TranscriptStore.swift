import Foundation

/// Why: a transcript is as private as its recording, and must go with it.
/// What: one file in the directory of the recording. So it is outside the backup, and deleting the recording
/// deletes it. It has the protection class of the recordings.
/// While a run may still be cancelled, its words are in a second file, which counts instead of the first one. So the
/// first one is never changed before the run is complete, and a cancel only removes a file, also on a full disk.
/// Test: `TranscriptStoreTests`, `theEarlierTranscriptIsBackWhenCancelReturns`; the protection class needs a real device.
enum TranscriptStore {
    static let name = "transcript.json"
    private static let draftName = "transcript-new.json"

    /// Nil when there is none. An unreadable one is an error.
    static func load(from recording: Recording) throws -> Transcript? {
        try contents(of: recording).map { try JSONDecoder().decode(Transcript.self, from: $0) }
    }

    /// The file that counts, readable or not. Nil when there is none.
    static func contents(of recording: Recording) throws -> Data? {
        for file in [draft(recording), url(recording)] {
            do { return try Data(contentsOf: file) } catch let error as CocoaError where error.code == .fileReadNoSuchFile {}
        }
        return nil
    }

    /// Replaces the one before in one step. Fails when the recording is gone.
    static func save(_ transcript: Transcript, to recording: Recording) throws {
        try saveDraft(transcript, to: recording)
        try keepDraft(of: recording)
    }

    /// It counts from now on, until `removeDraft`. The transcript before it stays on the disk.
    static func saveDraft(_ transcript: Transcript, to recording: Recording) throws {
        try write(try JSONEncoder().encode(transcript), to: draft(recording))
    }

    /// Makes a draft the transcript, in one step. Nothing happens without a draft.
    static func keepDraft(of recording: Recording) throws {
        let result = draft(recording).withUnsafeFileSystemRepresentation { from in
            url(recording).withUnsafeFileSystemRepresentation { to -> Int32 in
                guard let from, let to else { return EINVAL }
                return rename(from, to) == 0 ? 0 : errno
            }
        }
        guard result == 0 || result == ENOENT else { throw POSIXError(POSIXErrorCode(rawValue: result) ?? .EIO) }
    }

    /// The transcript from before counts again.
    static func removeDraft(of recording: Recording) throws {
        do { try FileManager.default.removeItem(at: draft(recording)) } catch let error as CocoaError where error.code == .fileNoSuchFile {}
    }

    /// Replaces the transcript by these bytes, also unreadable ones. Only tests need it.
    static func restore(_ contents: Data, to recording: Recording) throws { try write(contents, to: url(recording)) }

    private static func write(_ data: Data, to url: URL) throws {
        try data.write(to: url, options: [.atomic, .completeFileProtectionUnlessOpen])
        guard WaveFile.hasProtection else { return }
        guard try WaveFile.protection(of: url) == .completeUnlessOpen else {
            try FileManager.default.removeItem(at: url)
            throw WaveFile.NotProtected()
        }
    }

    private static func url(_ recording: Recording) -> URL { recording.directory.appending(path: name) }
    private static func draft(_ recording: Recording) -> URL { recording.directory.appending(path: draftName) }
}
