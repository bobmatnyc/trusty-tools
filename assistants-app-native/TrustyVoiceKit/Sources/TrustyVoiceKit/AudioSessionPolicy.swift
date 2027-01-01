// Derived from Muesli for iOS, https://github.com/Muesli-HQ/muesli-ios
// base 38739a0b0f5b5e5948e3a42165dad27b900fb09a, Muesli/AudioInputRouteManager.swift.
// Copyright (c) 2026 Pranav Hari. MIT License; full text in LICENSE-muesli-ios.
// Modifications Copyright (c) 2026 Bob Matsuoka.

#if os(iOS)
import AVFAudio

/// Why: an app has one shared `AVAudioSession`, and an app that also plays speech must own it.
/// What: `managed` lets the capture configure and activate the session when it starts or
/// restarts, and release it when it ends. With `appOwned` the package never configures,
/// activates or releases it: the app activates a category that records before `start()` and
/// again before `resume()`, and releases it after the capture ends.
/// Test: `managedSessionUsesTheChosenConfiguration`, `appOwnedSessionIsNeverTouched`
public enum AudioSessionPolicy: Sendable, Equatable {
    case managed(Configuration)
    case appOwned

    /// What the session is set to before it is activated.
    public struct Configuration: Sendable, Equatable {
        public let category: AVAudioSession.Category
        public let mode: AVAudioSession.Mode
        public let options: AVAudioSession.CategoryOptions

        public init(category: AVAudioSession.Category, mode: AVAudioSession.Mode,
                    options: AVAudioSession.CategoryOptions) {
            self.category = category
            self.mode = mode
            self.options = options
        }

        /// Upstream's recording setup: other apps keep playing, Bluetooth microphones are allowed.
        public static let recording = Configuration(
            category: .playAndRecord, mode: .spokenAudio,
            options: [.mixWithOthers, .allowBluetoothHFP, .allowBluetoothA2DP, .defaultToSpeaker])
    }

    func activateShared() throws { try activate(AVAudioSession.sharedInstance()) }
    func releaseShared() throws { try release(AVAudioSession.sharedInstance()) }

    func activate(_ session: some AudioSessionControl) throws {
        guard case .managed(let configuration) = self else { return }
        try session.setCategory(configuration.category, mode: configuration.mode, options: configuration.options)
        try session.setActive(true, options: [])
    }

    func release(_ session: some AudioSessionControl) throws {
        guard case .managed = self else { return }
        try session.setActive(false, options: .notifyOthersOnDeactivation)
    }
}

/// The calls the policy makes, so that a test can record them.
protocol AudioSessionControl {
    func setCategory(_ category: AVAudioSession.Category, mode: AVAudioSession.Mode,
                     options: AVAudioSession.CategoryOptions) throws
    func setActive(_ active: Bool, options: AVAudioSession.SetActiveOptions) throws
}

extension AVAudioSession: AudioSessionControl {}
#endif
