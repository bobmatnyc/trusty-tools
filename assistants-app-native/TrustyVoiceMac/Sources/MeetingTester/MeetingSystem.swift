import AVFoundation
import FileTranscript

/// The real parts of `MeetingTesterModel`.
extension MeetingPorts {
    @MainActor static func live(text: FileTranscriptModel) -> MeetingPorts {
        MeetingPorts(
            capture: SystemMeetingCapture(), player: TrackPlayer(),
            microphoneIsAllowed: {
                switch AVCaptureDevice.authorizationStatus(for: .audio) {
                case .authorized: true
                case .notDetermined: await AVCaptureDevice.requestAccess(for: .audio)
                default: false
                }
            },
            freeBytes: {
                // Not a stored URL: that would remember the first answer.
                let home = URL(filePath: NSHomeDirectory(), directoryHint: .isDirectory)
                return try? home.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey])
                    .volumeAvailableCapacityForImportantUsage
            },
            now: { SoundClock.now },
            makeText: { text.openMeeting($0) },
            closeText: { directory in
                if text.file?.deletingLastPathComponent().pathComponents == directory.pathComponents { text.close() }
            },
            pause: { try? await Task.sleep(for: $0) })
    }
}

/// The clock that Core Audio uses for the times of its sound.
enum SoundClock {
    static var now: Double { AVAudioTime.seconds(forHostTime: mach_absolute_time()) }
}

/// Why: both tracks are heard as in the meeting.
/// What: a player for each track, started at the same moment of the output device.
/// Test: by hand on a Mac.
@MainActor final class TrackPlayer: NSObject, MeetingPlayer, AVAudioPlayerDelegate {
    private var players: [AVAudioPlayer] = []
    private var ended: (@MainActor () -> Void)?

    func play(_ files: [URL], ended: @escaping @MainActor () -> Void) throws {
        stop()
        guard !files.isEmpty else { throw CocoaError(.fileReadCorruptFile) }
        let new = try files.map { try AVAudioPlayer(contentsOf: $0) }
        guard new.allSatisfy({ $0.prepareToPlay() }) else { throw CocoaError(.fileReadUnknown) }
        let start = new[0].deviceCurrentTime + 0.2
        guard new.allSatisfy({ $0.play(atTime: start) }) else {
            new.forEach { $0.stop() }
            throw CocoaError(.fileReadUnknown)
        }
        new[0].delegate = self
        players = new
        self.ended = ended
    }

    func stop() {
        players.forEach { $0.stop() }
        players = []
        ended = nil
    }

    nonisolated func audioPlayerDidFinishPlaying(_ player: AVAudioPlayer, successfully flag: Bool) {
        let finished = ObjectIdentifier(player)
        Task { @MainActor in
            // An older player can end after a newer one has started.
            guard let first = players.first, ObjectIdentifier(first) == finished, let ended else { return }
            stop()
            ended()
        }
    }
}
