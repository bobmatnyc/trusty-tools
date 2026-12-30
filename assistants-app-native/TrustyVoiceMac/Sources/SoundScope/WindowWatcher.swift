import AppKit
import SwiftUI

/// Tells whether any part of the window can be seen. SwiftUI does not stop a view in a covered or closed window.
struct WindowWatcher: NSViewRepresentable {
    let change: @MainActor (Bool) -> Void

    init(_ change: @escaping @MainActor (Bool) -> Void) { self.change = change }

    func makeNSView(context: Context) -> Watcher { Watcher(change) }
    func updateNSView(_ view: Watcher, context: Context) {}

    final class Watcher: NSView {
        private let change: @MainActor (Bool) -> Void
        /// macOS has reported this window as visible at least once. Before that, "not visible" is not believed:
        /// a flat line would look like a dead microphone.
        private var wasSeen = false

        init(_ change: @escaping @MainActor (Bool) -> Void) {
            self.change = change
            super.init(frame: .zero)
        }

        required init?(coder: NSCoder) { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            let name = NSWindow.didChangeOcclusionStateNotification
            NotificationCenter.default.removeObserver(self, name: name, object: nil)
            guard let window else { return }
            wasSeen = false
            NotificationCenter.default.addObserver(self, selector: #selector(look), name: name, object: window)
            look()
        }

        @objc private func look() {
            let isVisible = window?.occlusionState.contains(.visible) == true
            wasSeen = wasSeen || isVisible
            let answer = isVisible || !wasSeen
            // Not during a view update.
            Task { [change] in change(answer) }
        }
    }
}
