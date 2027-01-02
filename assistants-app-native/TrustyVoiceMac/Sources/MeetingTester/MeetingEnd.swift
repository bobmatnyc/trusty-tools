/// Why a recording ended. It is kept with the recording.
public enum MeetingEnd: String, Codable, CaseIterable, Sendable {
    case stopped, quit, asleep, fullClosed
    case limit, lowSpace, writeFailed, appQuit, microphoneLost, othersLost, captureFailed
    /// No end was written: a crash, a power cut, or files that could not be closed. Found at the next start.
    case interrupted

    /// Nil for the user's own Stop.
    /// Test: `everyEndSaysWhy`
    public var line: String? {
        switch self {
        case .stopped: nil
        case .quit: "The recording ended because Trusty Voice was quit."
        case .asleep: "The recording ended because the Mac went to sleep, its screen went dark or was locked, or another user came."
        case .fullClosed: "The recording ended because the window was closed or changed to Mini."
        case .limit: "The recording ended at the limit of \(MeetingTesterModel.maximumHours) hours."
        case .lowSpace: "The recording ended because the disk is almost full."
        case .writeFailed: "The recording ended because the sound could not be saved. What was saved before is kept."
        case .appQuit: "The recording ended because the app was quit."
        case .microphoneLost: "The recording ended because no microphone could be opened any more."
        case .othersLost: "The recording ended because the sound of the app could not be read any more."
        case .captureFailed: "The recording did not start: macOS did not give the sound. Check the microphone, and System Audio Recording Only in "
            + "Privacy & Security."
        case .interrupted: "This recording was not closed properly. The last seconds may be missing."
        }
    }
}

/// Why: macOS gives silence and no error when a permission is missing, so silence itself must be noticed.
/// What: what is wrong with a track now. A meeting where nobody speaks looks the same as a missing permission, so
/// the lines say both.
/// Test: `aSilentTrackIsNoticed`
public enum TrackWarning: Hashable, Sendable {
    case microphoneSilent
    case othersSilent, othersQuiet
    /// The app sends no sound to any device.
    case appNotPlaying
    /// The app plays, but not even silence arrives, also after the tap was opened again.
    case othersMissing

    static let firstSeconds = 5.0, microphoneSeconds = 10.0, othersSeconds = 120.0
    /// Without any piece from an app that plays, the tap is opened again; after twice as long there is a line.
    static let tapSeconds = 5.0

    /// `lastHeard`: when a track had sound that is not pure silence, in seconds of the recording. `missing`: for how long
    /// the app has played without any piece of the others.
    /// `hasOthers`: false in a meeting in person, which has the microphone only.
    static func all(seconds: Double, lastHeard: [MeetingTrack: Double], appPlays: Bool, missing: Double = 0,
                    hasOthers: Bool = true) -> [TrackWarning] {
        var found: [TrackWarning] = []
        // Even a quiet room gives a microphone some noise.
        if seconds - (lastHeard[.me] ?? 0) >= (lastHeard[.me] == nil ? firstSeconds : microphoneSeconds) {
            found.append(.microphoneSilent)
        }
        guard hasOthers else { return found }
        if let last = lastHeard[.others] {
            // The call may have moved to another app. While this one plays, the permission is there, and only a long
            // silence is worth a line.
            if !appPlays, seconds - last >= microphoneSeconds { found.append(.appNotPlaying) }
            else if appPlays, seconds - last >= othersSeconds { found.append(.othersQuiet) }
            if missing >= 2 * tapSeconds { found.append(.othersMissing) }
        } else if seconds >= firstSeconds {
            found.append(appPlays ? .othersSilent : .appNotPlaying)
        }
        return found
    }

    public var line: String {
        switch self {
        case .microphoneSilent:
            "Your microphone gives no sound, so you are not recorded. Check the input in Sound settings."
        case .othersSilent:
            "The others are not heard. If somebody speaks now, macOS may not allow it: switch on Trusty Voice under "
                + "System Audio Recording Only, then stop and record again."
        case .appNotPlaying: "The others are not heard: the app plays no sound at the moment."
        case .othersMissing: "The others are not recorded: macOS gives no sound of the app, although it plays. Stop and record again."
        case .othersQuiet: "Nothing was heard from the others for two minutes."
        }
    }
}

/// What the pane says while nothing is recorded.
public enum MeetingMessage: Equatable, Sendable {
    case saved(MeetingEnd, missing: [MeetingTrack])
    /// `end` came before any sound.
    case nothingRecorded(MeetingEnd)
    /// The files are there, but their end could not be written.
    case notClosed(MeetingEnd)
    case microphoneMissing, microphoneBusy, notEnoughSpace, cannotSave
    /// A crash left it, and this start of the app found it.
    case recovered
    case playFailed, deleteFailed, listFailed
    /// The text of a recording. The recording itself is not touched.
    case textNotSaved, textUnreadable
    /// Only silence; the empty files stay until the user deletes them.
    case onlySilence(MeetingEnd)

    /// Test: `everyEndSaysWhy`
    public var line: String {
        switch self {
        case .saved(let end, let missing):
            Self.join(end, ["The recording is saved."] + missing.map(\.missingLine))
        case .nothingRecorded(let end): Self.join(end, ["Nothing was recorded."])
        case .notClosed(let end):
            Self.join(end, ["The recording could not be closed.",
                            "Its last seconds may be missing, or a moment from after the end may be in it.",
                            "The next start of Trusty Voice makes it playable, but does not remove that moment."])
        case .microphoneMissing: "Nothing was recorded: Trusty Voice may not use the microphone."
        case .microphoneBusy: "The microphone is in use by a dictation or by the other tester. End that first."
        case .notEnoughSpace: "Not enough free space. A recording needs at least \(MeetingTesterModel.startBytes / 1_000_000) MB free."
        case .cannotSave: "Nothing was recorded: the file could not be made. Check the free space."
        case .recovered: "A recording that was not finished was found and kept. Its last seconds may be missing."
        case .playFailed: "This recording could not be played."
        case .deleteFailed: "The recording and its text were not deleted, or not completely. Try again."
        case .textNotSaved: "The text could not be saved. Check the free space."
        case .textUnreadable: "The saved text of this recording cannot be read. Make the text again; the sound is not changed."
        case .listFailed: "The recordings could not be listed, or an unfinished one could not be repaired."
        case .onlySilence(let end):
            Self.join(end, ["Only silence was recorded. The empty recording is in the list until you delete it."])
        }
    }

    private static func join(_ end: MeetingEnd, _ lines: [String]) -> String {
        let all: [String] = end.line.map { [$0] + lines } ?? lines
        return all.joined(separator: " ")
    }
}

extension MeetingTrack {
    /// For a recording in which this track is empty.
    public var missingLine: String {
        switch self {
        case .me: "Your microphone gave no sound: only the others are in it."
        case .others: "The others were not heard: only your microphone is in it."
        }
    }
}
