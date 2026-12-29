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
    private var retry: Task<Void, Never>?

    init(app: DictationController) {
        self.app = app
        super.init()
        NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(appChanged),
                                                          name: NSWorkspace.didActivateApplicationNotification, object: nil)
        follow()
    }

    private func follow() {
        let wants = withObservationTracking { app.wantsReadyCue } onChange: { [weak self] in
            Task { @MainActor in self?.follow() }
        }
        guard wants != isWatching else { return }
        isWatching = wants
        if wants { appChanged() } else {
            leave()
            app.focusChanged()
        }
    }

    @objc private func appChanged() {
        guard isWatching else { return }
        leave()
        attach(tries: 3)
        app.focusChanged()
    }

    /// The run loop lets go of the old app, so none of its messages arrive after this.
    private func leave() {
        retry?.cancel()
        if let observer { CFRunLoopRemoveSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(observer), .defaultMode) }
        observer = nil
    }

    /// An app that has just started may not answer yet.
    private func attach(tries: Int) {
        guard let front = NSWorkspace.shared.frontmostApplication?.processIdentifier, front != getpid() else { return }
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
        guard creation == .success, let made else { return }
        let element = AXUIElementCreateApplication(front)
        AXUIElementSetMessagingTimeout(element, 0.2)
        let context = Unmanaged.passUnretained(self).toOpaque()
        let status = AXObserverAddNotification(made, element, kAXFocusedUIElementChangedNotification as CFString, context)
        guard status == .success else {
            guard status == .cannotComplete, tries > 1 else { return }
            retry = Task { [weak self] in
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled, let self else { return }
                self.attach(tries: tries - 1)
                self.app.focusChanged()
            }
            return
        }
        // Without this one a closed window could leave the cue on in an app that does not tell about its fields then.
        AXObserverAddNotification(made, element, kAXFocusedWindowChangedNotification as CFString, context)
        CFRunLoopAddSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(made), .defaultMode)
        observer = made
    }
}
