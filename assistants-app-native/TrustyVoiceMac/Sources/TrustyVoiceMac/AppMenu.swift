import AppKit
import SwiftUI

/// Why: Quit, the version and the check for updates must be found without the menu bar, which another app can cover.
/// What: opens the menu of the robot at a place in Mini or Full. It opens a moment later, from the run loop, so neither a button nor
/// VoiceOver waits until it is closed.
/// Test: by hand on a Mac.
final class MenuAnchor: NSView {
    private var shown: NSMenu?

    func open(_ menu: NSMenu) {
        shown = menu
        perform(#selector(pop), with: nil, afterDelay: 0)
    }

    /// It only marks a place.
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    @objc private func pop() { shown?.popUp(positioning: nil, at: NSPoint(x: 0, y: isFlipped ? bounds.maxY : 0), in: self) }
}

struct MenuPlace: NSViewRepresentable {
    let anchor: MenuAnchor
    func makeNSView(context: Context) -> MenuAnchor { anchor }
    func updateNSView(_ view: MenuAnchor, context: Context) {}
}

/// In Full, beside the shortcut.
struct MenuButton: View {
    let menu: NSMenu
    @State private var anchor = MenuAnchor()

    var body: some View {
        RoundButton(name: "Menu with version, updates and Quit", symbol: "ellipsis", size: 36) { anchor.open(menu) }
            .background(MenuPlace(anchor: anchor))
    }
}
