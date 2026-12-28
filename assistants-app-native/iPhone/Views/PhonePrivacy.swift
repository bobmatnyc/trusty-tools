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
/// a running reply go on for that time.
@MainActor final class BackgroundTime {
    private var id = UIBackgroundTaskIdentifier.invalid

    func begin() {
        guard id == .invalid else { return }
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
/// check. A device lock locks the gate. The timer is an addition; every signature checks on its own.
/// Test: the gate calls in `SignInGateTests`; the notices themselves need a real device.
struct SessionGuard: ViewModifier {
    let gate: PhoneGate
    @State private var cover = PrivacyCover()
    @State private var time = BackgroundTime()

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
                gate.deviceLocked()
                time.end()
            }
            .onReceive(notice(UIApplication.willEnterForegroundNotification)) { _ in gate.checkExpiry() }
            .onReceive(notice(UIApplication.didBecomeActiveNotification)) { _ in
                time.end()
                gate.becameActive()
                cover.hide()
            }
            .task {
                while !Task.isCancelled {
                    gate.checkExpiry()
                    do { try await Task.sleep(for: .seconds(30)) } catch { return }
                }
            }
    }
}
