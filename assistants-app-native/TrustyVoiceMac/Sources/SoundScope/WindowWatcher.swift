import AppKit
import SwiftUI

/// Why: macOS may report a new window as not visible at first, and a flat line would look like a dead microphone.
/// What: a window counts as visible until macOS has reported it as visible once. From then on the report counts.
/// Test: `WindowSightTests`
package struct WindowSight {
    private var wasSeen = false

    package init() {}

    package mutating func isVisible(reported: Bool) -> Bool {
        wasSeen = wasSeen || reported
        return reported || !wasSeen
    }
}

extension View {
    /// For a view that stays as long as its window. A view that comes and goes begins anew with "visible until seen", also in a
    /// covered window.
    public func onWindowVisibility(_ change: @escaping @MainActor (Bool) -> Void) -> some View {
        background(WindowWatcher(change).allowsHitTesting(false))
    }
}

/// Tells whether any part of the window can be seen. SwiftUI does not stop a view in a covered or closed window.
struct WindowWatcher: NSViewRepresentable {
    let change: @MainActor (Bool) -> Void

    init(_ change: @escaping @MainActor (Bool) -> Void) { self.change = change }

    func makeNSView(context: Context) -> Watcher { Watcher(change) }
    func updateNSView(_ view: Watcher, context: Context) {}

    final class Watcher: NSView {
        private let change: @MainActor (Bool) -> Void
        private var sight = WindowSight()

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
            sight = WindowSight()
            NotificationCenter.default.addObserver(self, selector: #selector(look), name: name, object: window)
            look()
        }

        @objc private func look() {
            let answer = sight.isVisible(reported: window?.occlusionState.contains(.visible) == true)
            // Not during a view update.
            Task { [change] in change(answer) }
        }
    }
}
