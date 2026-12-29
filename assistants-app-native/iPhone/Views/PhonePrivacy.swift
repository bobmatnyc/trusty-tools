import SwiftUI
import UIKit

/// Why: the app switcher keeps a picture of the app, and a locked app must not show a conversation while
/// it comes back (#13125, plan 2026-12-09, A-6).
/// What: a window of its own above everything, so it also hides sheets, alerts and menus, and no change
/// of the views below takes it away.
/// Test: `testCoverStandsAboveEverythingUntilHidden`.
@MainActor final class PrivacyCover {
    private(set) var window: UIWindow?

    func show() {
        guard window == nil,
              let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }).first else { return }
        let cover = UIWindow(windowScene: scene)
        cover.windowLevel = UIWindow.Level.alert + 1
        cover.rootViewController = UIHostingController(rootView: PrivacyMark())
        cover.isHidden = false
        window = cover
    }

    func hide() {
        window?.isHidden = true
        window = nil
    }
}

private struct PrivacyMark: View {
    var body: some View {
        TrustyMark(size: 58).frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Foundry.canvas.ignoresSafeArea())
    }
}

/// Why: iOS tells an app that the device locks about ten seconds after the lock, and suspends it before that (#13125).
/// What: asks for the time that iOS allows after a move to the background, so the notice arrives. It also lets
/// a running reply go on for that time. A device lock ends it, and none starts before the return to the app.
/// Test: `testALockedDeviceStartsNoBackgroundTask`.
@MainActor final class BackgroundTime {
    private var id = UIBackgroundTaskIdentifier.invalid
    private var locked = false
    /// For tests.
    var running: Bool { id != .invalid }

    func deviceLocked() {
        locked = true
        end()
    }

    func becameActive() {
        locked = false
        end()
    }

    func begin() {
        guard id == .invalid, !locked else { return }
        id = UIApplication.shared.beginBackgroundTask(withName: "device-lock") { [weak self] in
            MainActor.assumeIsolated { self?.end() }
        }
    }

    func end() {
        guard id != .invalid else { return }
        UIApplication.shared.endBackgroundTask(id)
        id = .invalid
    }
}

/// Why: the lock must come before the first picture after a return, and in every state of the app (#13125 B-3).
/// What: covers the app from `inactive` on, checks the window at the return, and takes the cover away after the
/// check. A device lock counts as a trip to the background, and nothing is signed or sent until the return.
/// The timer is an addition; every signature checks on its own.
/// Test: `testCoverStandsBeforeTheLockIsHandledAndGoesAfterTheCheck` and the gate calls in `DeviceLockTests` and
/// `SignInGateTests`; when iOS sends the notices needs a real device.
struct SessionGuard: ViewModifier {
    let gate: PhoneGate
    @State var cover = PrivacyCover()
    @State var time = BackgroundTime()

    private func notice(_ name: Notification.Name) -> NotificationCenter.Publisher { NotificationCenter.default.publisher(for: name) }

    func body(content: Content) -> some View {
        content
            .onReceive(notice(UIApplication.willResignActiveNotification)) { _ in cover.show() }
            .onReceive(notice(UIApplication.didEnterBackgroundNotification)) { _ in
                cover.show()
                time.begin()
                gate.enteredBackground()
            }
            .onReceive(notice(UIApplication.protectedDataWillBecomeUnavailableNotification)) { _ in
                cover.show()
                gate.deviceLocked()
                time.deviceLocked()
            }
            .onReceive(notice(UIApplication.willEnterForegroundNotification)) { _ in gate.checkExpiry() }
            .onReceive(notice(UIApplication.didBecomeActiveNotification)) { _ in
                time.becameActive()
                gate.becameActive()
                cover.hide()
            }
            .task {
                while !Task.isCancelled {
                    await gate.tick()
                    do { try await Task.sleep(for: .seconds(30)) } catch { return }
                }
            }
    }
}

/// Why: the workspace outlives a short trip to the background and a device lock; the microphone and speech must not (#13125).
/// What: ends both at either notice. Nothing starts them again at the return.
/// Test: `testMicrophoneAndSpeechDoNotRestartAfterADeviceLock`.
struct VoiceEnds: ViewModifier {
    let voiceChat: PhoneVoiceChat

    func body(content: Content) -> some View {
        content
            .onReceive(NotificationCenter.default.publisher(for: UIApplication.didEnterBackgroundNotification)) { _ in
                voiceChat.stopListening()
            }
            .onReceive(NotificationCenter.default.publisher(for: UIApplication.protectedDataWillBecomeUnavailableNotification)) { _ in
                voiceChat.stopListening()
            }
    }
}
