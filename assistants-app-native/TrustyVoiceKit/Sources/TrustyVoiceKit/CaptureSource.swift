import AVFAudio

/// What a source reports. The source never touches a buffer again once it is sent.
enum SourceEvent: @unchecked Sendable {
    case buffer(AVAudioPCMBuffer)
    case interruptionBegan
    case interruptionEnded(shouldResume: Bool)
    case routeChanged(AVAudioSession.RouteChangeReason)
    /// The input stopped because its hardware format changed; `restart()` recovers it.
    case configurationChanged
    case mediaServicesReset
}

/// Why: tests need a capture without a microphone.
/// What: `StreamingCapture` calls everything except `requestAccess` on its own serial queue.
/// `drain` completes, on any thread, after the source has sent all audio captured before the
/// call (true) or has given up (false). `stop` is safe to call when not started.
/// Test: `FakeSource` stands in for the microphone in `StreamingCaptureTests`.
protocol CaptureSource: AnyObject, Sendable {
    func requestAccess() async -> Bool
    func start(_ receive: @escaping @Sendable (SourceEvent) -> Void) throws
    func restart() throws
    func drain(_ completion: @escaping @Sendable (Bool) -> Void)
    func stop() throws
}
