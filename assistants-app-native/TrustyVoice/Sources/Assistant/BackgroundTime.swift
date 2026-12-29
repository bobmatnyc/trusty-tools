import UIKit

/// Time to finish something after the app has left the screen. One object for one use.
@MainActor protocol BackgroundTime: AnyObject {
    /// `expired` must finish at once.
    func begin(expired: @escaping @MainActor () -> Void)
    func end()
}

/// Asks iOS not to suspend the app until `end`. iOS can refuse, and it can end the time early.
@MainActor final class AppBackgroundTime: BackgroundTime {
    private var id = UIBackgroundTaskIdentifier.invalid

    func begin(expired: @escaping @MainActor () -> Void) {
        id = UIApplication.shared.beginBackgroundTask(withName: "Cancel on the Mac") { expired() }
    }

    func end() {
        guard id != .invalid else { return }
        UIApplication.shared.endBackgroundTask(id)
        id = .invalid
    }
}
