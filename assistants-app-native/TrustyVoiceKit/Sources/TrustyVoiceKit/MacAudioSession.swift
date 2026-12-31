#if os(macOS)
/// Why: macOS has no `AVAudioSession`: nothing to configure, to activate or to release, and no calls that interrupt.
/// What: the names that the package uses, so that all other files are the same for iPhone and Mac. A changed device
/// arrives as `AVAudioEngineConfigurationChange`, which the microphone sources watch themselves. Sleep and a locked
/// screen are the app's to notice.
/// Test: by compiling for macOS; the iPhone tests cover the callers.
public enum AudioSessionPolicy: Sendable, Equatable {
    case managed(Configuration)
    case appOwned

    public struct Configuration: Sendable, Equatable {
        public static let recording = Configuration()
        public static let conversation = Configuration()
    }

    func activateShared() throws {}
    func releaseShared() throws {}
}

/// Named as on the iPhone. The Mac never sends one.
public enum AudioRouteChange: UInt, Sendable {
    case unknown = 0, newDeviceAvailable = 1, oldDeviceUnavailable = 2
}

final class SessionObserver {
    init(_ receive: @escaping @Sendable (SourceEvent) -> Void) {}
}
#else
import AVFAudio

public typealias AudioRouteChange = AVAudioSession.RouteChangeReason
#endif
