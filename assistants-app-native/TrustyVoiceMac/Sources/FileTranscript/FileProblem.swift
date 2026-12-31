import Foundation

/// Why: the user reads one plain line about what happened to their file and what they can do.
/// Test: `everyProblemSaysWhatHappened`
public enum FileProblem: Error, Equatable, Sendable {
    case unreadable, tooLong, noSpeech, noSpace, textFailed, downloadFailed
    /// No speech in the part that is there, of this many seconds.
    case noSpeechBeforeEarlyEnd(Double)
    /// Apple's recognition does not work here or not in this language; the reason comes with it.
    case unsupported(String)

    public var line: String {
        switch self {
        case .unreadable: "This file cannot be read as sound. It may be damaged, protected or in a format that macOS does not know."
        case .tooLong: "This file is longer than \(SoundCopy.maximumHours) hours, which is the limit. Cut it into shorter parts first."
        case .noSpeech: "No speech was found in this file."
        case .noSpeechBeforeEarlyEnd(let seconds): "\(FileProblem.noSpeech.line) \(FileTranscript.earlyEnd(at: seconds))"
        case .noSpace: "There is not enough free space for the temporary copy. An hour of sound needs about 115 MB. "
            + "A file that is cut off needs its own size too."
        case .textFailed: "Apple's speech recognition failed for this file. Try again."
        case .downloadFailed: "Apple's speech files were not downloaded. Check the network and the free space, then try again."
        case .unsupported(let reason): reason
        }
    }

    init(_ error: any Error) {
        self = switch error {
        case let problem as FileProblem: problem
        case TranscriptError.unavailable(let reason): .unsupported(reason)
        case TranscriptError.noSound: .noSpeech
        case _ where Self.isFull(error): .noSpace
        default: .textFailed
        }
    }

    private static func isFull(_ error: any Error) -> Bool {
        let error = error as NSError
        if error.domain == NSCocoaErrorDomain, error.code == CocoaError.fileWriteOutOfSpace.rawValue { return true }
        if error.domain == NSPOSIXErrorDomain { return [Int(ENOSPC), Int(EDQUOT)].contains(error.code) }
        return (error.userInfo[NSUnderlyingErrorKey] as? any Error).map(isFull) ?? false
    }
}
