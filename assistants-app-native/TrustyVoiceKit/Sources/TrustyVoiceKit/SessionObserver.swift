#if os(iOS)
import AVFAudio

/// Why: the system announces interruptions and route changes only by notification.
/// What: turns the audio session's notifications into `SourceEvent`s until released.
/// Test: `sessionNotificationsBecomeEvents`, `unreadableInterruptionCountsAsAPause`
final class SessionObserver {
    private let center: NotificationCenter
    private var tokens: [any NSObjectProtocol] = []

    init(center: NotificationCenter = .default, _ receive: @escaping @Sendable (SourceEvent) -> Void) {
        self.center = center
        for name in [AVAudioSession.interruptionNotification, AVAudioSession.routeChangeNotification,
                     AVAudioSession.mediaServicesWereResetNotification] {
            tokens.append(center.addObserver(forName: name, object: nil, queue: nil) { note in
                receive(Self.event(from: note))
            })
        }
    }

    deinit { tokens.forEach { center.removeObserver($0) } }

    private static func event(from note: Notification) -> SourceEvent {
        func value(_ key: String) -> UInt? { note.userInfo?[key] as? UInt }
        switch note.name {
        case AVAudioSession.interruptionNotification:
            // A type this code cannot read still means that the microphone is in doubt.
            guard value(AVAudioSessionInterruptionTypeKey) == AVAudioSession.InterruptionType.ended.rawValue else {
                return .interruptionBegan
            }
            let options = AVAudioSession.InterruptionOptions(rawValue: value(AVAudioSessionInterruptionOptionKey) ?? 0)
            return .interruptionEnded(shouldResume: options.contains(.shouldResume))
        case AVAudioSession.routeChangeNotification:
            let reason = value(AVAudioSessionRouteChangeReasonKey)
                .flatMap { AVAudioSession.RouteChangeReason(rawValue: $0) }
            return .routeChanged(reason ?? .unknown)
        default:
            return .mediaServicesReset
        }
    }
}
#endif
