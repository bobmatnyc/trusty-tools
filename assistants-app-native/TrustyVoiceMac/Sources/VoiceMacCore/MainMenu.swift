import AppKit

/// Why: the user wants only File with Quit in the menu bar. But Command-V, also the one of dictation, reaches a text field of
/// this app only through a menu item.
/// What: the name menu, which is empty, and File. The items for the other keys are hidden in File, and their keys work.
/// An entry that macOS adds by itself is hidden too.
/// Test: `MainMenuTests`; on the screen checks M7 to M10 of the checks page.
@MainActor public final class MainMenu: NSObject, NSMenuDelegate, NSMenuItemValidation {
    public let menu = NSMenu()
    private let quitItem: NSMenuItem
    private let canQuit: @MainActor () -> Bool
    private let quit: @MainActor () -> Void

    public init(canQuit: @escaping @MainActor () -> Bool, quit: @escaping @MainActor () -> Void) {
        self.canQuit = canQuit
        self.quit = quit
        quitItem = NSMenuItem(title: "Quit Trusty Voice", action: #selector(quitApp), keyEquivalent: "q")
        super.init()
        quitItem.target = self
        let name = NSMenu(title: "Trusty Voice"), file = NSMenu(title: "File")
        file.addItem(quitItem)
        for (title, action, key) in [("Close Window", #selector(NSWindow.performClose(_:)), "w"), ("Cut", #selector(NSText.cut(_:)), "x"),
                                     ("Copy", #selector(NSText.copy(_:)), "c"), ("Paste", #selector(NSText.paste(_:)), "v"),
                                     ("Select All", #selector(NSText.selectAll(_:)), "a")] {
            file.addItem(withTitle: title, action: action, keyEquivalent: key)
        }
        // The first item is always the menu of the app; macOS writes its name.
        for part in [name, file] {
            part.delegate = self
            menuNeedsUpdate(part)
            menu.addItem(withTitle: part.title, action: nil, keyEquivalent: "").submenu = part
        }
    }

    /// macOS asks before it shows a menu.
    public func menuNeedsUpdate(_ menu: NSMenu) {
        for item in menu.items where item !== quitItem {
            item.allowsKeyEquivalentWhenHidden = true
            item.isHidden = true
        }
    }

    public func validateMenuItem(_ menuItem: NSMenuItem) -> Bool { menuItem !== quitItem || canQuit() }

    @objc private func quitApp() { quit() }
}
