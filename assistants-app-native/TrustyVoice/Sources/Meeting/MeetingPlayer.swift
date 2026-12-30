import AVFAudio
import Foundation

/// Plays the files of one recording.
@MainActor protocol MeetingPlayer: AnyObject {
    /// Plays the files one after the other. `ended` comes once, after the last one or with an error, but not
    /// after `stop`.
    func play(_ files: [URL], ended: @escaping @MainActor ((any Error)?) -> Void) throws
    func stop()
}

enum PlaybackError: LocalizedError {
    case refused, damaged, interrupted
    var errorDescription: String? {
        switch self {
        case .refused: "iOS did not start the playback."
        case .damaged: "A file could not be read."
        case .interrupted: "The audio was interrupted or a device was disconnected."
        }
    }
}

/// Why: a recording is several files, and it must not go on from the speaker when headphones are removed.
/// What: one `AVAudioPlayer` for each file. A seam between two files can be heard as a short gap.
/// Test: none; sound needs a real device. `MeetingListTests` use a fake.
@MainActor
final class FilePlayer: NSObject, MeetingPlayer, AVAudioPlayerDelegate {
    private var player: AVAudioPlayer?
    private var rest: [URL] = []
    private var ended: (@MainActor ((any Error)?) -> Void)?
    private var tokens: [any NSObjectProtocol] = []

    func play(_ files: [URL], ended: @escaping @MainActor ((any Error)?) -> Void) throws {
        stop()
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .spokenAudio)
        try session.setActive(true)
        rest = files
        observe()
        do { try next() } catch {
            stop()
            throw error
        }
        self.ended = ended
    }

    func stop() {
        ended = nil
        rest = []
        tokens.forEach { NotificationCenter.default.removeObserver($0) }
        tokens = []
        guard let player else { return }
        player.delegate = nil
        player.stop()
        self.player = nil
        // Another app's sound may stay quiet when this fails. The microphone sets the session again for itself.
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    private func next() throws {
        guard !rest.isEmpty else { throw PlaybackError.damaged }
        let new = try AVAudioPlayer(contentsOf: rest.removeFirst())
        new.delegate = self
        player = new
        guard new.play() else { throw PlaybackError.refused }
    }

    private func finish(_ error: (any Error)?) {
        let ended = self.ended
        stop()
        ended?(error)
    }

    nonisolated func audioPlayerDidFinishPlaying(_ player: AVAudioPlayer, successfully flag: Bool) {
        let id = ObjectIdentifier(player)
        Task { @MainActor in advance(id, isGood: flag) }
    }

    private func advance(_ id: ObjectIdentifier, isGood: Bool) {
        // The user may have started another recording in the meantime.
        guard let player, ObjectIdentifier(player) == id else { return }
        guard isGood else { finish(PlaybackError.damaged); return }
        guard !rest.isEmpty else { finish(nil); return }
        do { try next() } catch { finish(error) }
    }

    private func observe() {
        let center = NotificationCenter.default
        tokens.append(center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) {
            [weak self] note in
            let type = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            guard type != AVAudioSession.InterruptionType.ended.rawValue else { return }
            Task { @MainActor [weak self] in self?.finish(PlaybackError.interrupted) }
        })
        tokens.append(center.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) {
            [weak self] note in
            let reason = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
            guard reason == AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue else { return }
            Task { @MainActor [weak self] in self?.finish(PlaybackError.interrupted) }
        })
    }
}
