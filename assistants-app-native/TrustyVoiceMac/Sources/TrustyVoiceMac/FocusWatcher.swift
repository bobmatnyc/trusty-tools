import AppKit
import ApplicationServices
import Observation
import VoiceMacCore

/// Why: the cue "Ready to dictate" must follow a click, Tab and a change of app, and go at once when the focus leaves.
/// What: macOS tells which app comes to the front, and that app tells through Accessibility when its focus moves. No click, key
/// or mouse position is seen here, and only while `wantsReadyCue` anything is watched. What it means is decided in
/// `DictationController+Ready.swift`.
/// Test: by hand on a Mac; the rules in `ReadyCueTests`.
@MainActor final class FocusWatcher: NSObject {
    private let app: DictationController
    private var isWatching = false
    private var observer: AXObserver?

    init(app: DictationController) {
        self.app = app
        super.init()
        let news = NSWorkspace.shared.notificationCenter
        news.addObserver(self, selector: #selector(appChanged), name: NSWorkspace.didActivateApplicationNotification, object: nil)
        news.addObserver(self, selector: #selector(appEnded), name: NSWorkspace.didTerminateApplicationNotification, object: nil)
        follow()
    }

    private func follow() {
        let wants = withObservationTracking { app.wantsReadyCue } onChange: { [weak self] in
            Task { @MainActor in self?.follow() }
        }
        guard wants != isWatching else { return }
        isWatching = wants
        if wants {
            watch(NSWorkspace.shared.frontmostApplication)
        } else {
            leave()
            app.stopWatching()
        }
    }

    @objc private func appChanged(_ news: Notification) {
        if isWatching { watch(Self.app(in: news) ?? NSWorkspace.shared.frontmostApplication) }
    }

    @objc private func appEnded(_ news: Notification) {
        if let ended = Self.app(in: news) { app.appEnded(ended.processIdentifier) }
    }

    private static func app(in news: Notification) -> NSRunningApplication? {
        news.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
    }

    private func watch(_ front: NSRunningApplication?) {
        leave()
        guard let front else { return app.stopWatching() }
        app.appChanged(to: front.processIdentifier) { [weak self] in self?.attach(to: $0) ?? .refused }
    }

    /// The run loop lets go of the old app, so none of its messages arrive after this.
    private func leave() {
        if let observer { CFRunLoopRemoveSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(observer), .defaultMode) }
        observer = nil
    }

    /// Not for this app, which would wait for its own answer.
    private func attach(to front: Int32) -> WatchAnswer {
        guard front != getpid() else { return .refused }
        var made: AXObserver?
        // The watcher lives as long as the app, and macOS calls this on the main thread, where the source is.
        let creation = AXObserverCreate(front, { _, _, _, context in
            guard let context else { return }
            let address = UInt(bitPattern: context)
            MainActor.assumeIsolated {
                guard let context = UnsafeRawPointer(bitPattern: address) else { return }
                Unmanaged<FocusWatcher>.fromOpaque(context).takeUnretainedValue().app.focusChanged()
            }
        }, &made)
        guard creation == .success, let made else { return .refused }
        let element = AXUIElementCreateApplication(front)
        AXUIElementSetMessagingTimeout(element, 0.2)
        let context = Unmanaged.passUnretained(self).toOpaque()
        let status = AXObserverAddNotification(made, element, kAXFocusedUIElementChangedNotification as CFString, context)
        guard status == .success else { return status == .cannotComplete ? .notYet : .refused }
        // Without this one a closed window could leave the cue on in an app that does not tell about its fields then.
        AXObserverAddNotification(made, element, kAXFocusedWindowChangedNotification as CFString, context)
        CFRunLoopAddSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(made), .defaultMode)
        observer = made
        return .attached
    }
}
