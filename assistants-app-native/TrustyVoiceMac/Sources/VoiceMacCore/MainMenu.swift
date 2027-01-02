import AppKit

/// What the View menu asks for. `current` is nil while the modes are not in reach, and then its lines are off.
@MainActor public struct ModeLink {
    let current: @MainActor () -> FullSection?
    let choose: @MainActor (FullSection) -> Void
    let shortcut: @MainActor () -> Shortcut

    public init(current: @escaping @MainActor () -> FullSection?, choose: @escaping @MainActor (FullSection) -> Void,
                shortcut: @escaping @MainActor () -> Shortcut) {
        self.current = current
        self.choose = choose
        self.shortcut = shortcut
    }
}

/// Why: the user wants no more in the menu bar than File with Quit and the modes of Full. But Command-V, also the one of dictation,
/// reaches a text field of this app only through a menu item.
/// What: the name menu, which is empty, File, and View with the modes on Command-1 to Command-6 and a check mark at the shown one.
/// The items for the other keys are hidden in File, and their keys work.
/// An entry that macOS adds by itself is hidden too.
/// Test: `MainMenuTests`; by hand on the screen.
@MainActor public final class MainMenu: NSObject, NSMenuDelegate, NSMenuItemValidation {
    public let menu = NSMenu()
    private let quitItem: NSMenuItem
    /// The lines of View, also its heading.
    private var modeItems: [NSMenuItem] = []
    private let modes: ModeLink
    private let canQuit: @MainActor () -> Bool
    private let quit: @MainActor () -> Void

    public init(canQuit: @escaping @MainActor () -> Bool, modes: ModeLink, quit: @escaping @MainActor () -> Void) {
        self.canQuit = canQuit
        self.modes = modes
        self.quit = quit
        quitItem = NSMenuItem(title: "Quit Trusty Voice", action: #selector(quitApp), keyEquivalent: "q")
        super.init()
        quitItem.target = self
        let name = NSMenu(title: "Trusty Voice"), file = NSMenu(title: "File"), view = NSMenu(title: "View")
        file.addItem(quitItem)
        for (title, action, key) in [("Close Window", #selector(NSWindow.performClose(_:)), "w"), ("Cut", #selector(NSText.cut(_:)), "x"),
                                     ("Copy", #selector(NSText.copy(_:)), "c"), ("Paste", #selector(NSText.paste(_:)), "v"),
                                     ("Select All", #selector(NSText.selectAll(_:)), "a")] {
            file.addItem(withTitle: title, action: action, keyEquivalent: key)
        }
        modeItems = FullSection.finished.map { modeItem($0) }
            + [NSMenuItem.sectionHeader(title: FullSection.betaName)] + FullSection.beta.map { modeItem($0) }
        modeItems.forEach { view.addItem($0) }
        // The first item is always the menu of the app; macOS writes its name.
        for part in [name, file, view] {
            part.delegate = self
            menuNeedsUpdate(part)
            menu.addItem(withTitle: part.title, action: nil, keyEquivalent: "").submenu = part
        }
    }

    /// macOS asks before it shows a menu.
    public func menuNeedsUpdate(_ menu: NSMenu) {
        for item in menu.items where item !== quitItem && !modeItems.contains(where: { $0 === item }) {
            // What macOS adds to View, such as the tab bar, must not work unseen.
            item.allowsKeyEquivalentWhenHidden = menu.title != "View"
            item.isHidden = true
        }
        // The dictation shortcut goes first, so its key is not shown at a mode too.
        let shortcut = modes.shortcut()
        for item in modeItems {
            guard let section = Self.section(of: item) else { continue }
            item.keyEquivalent = shortcut.modifiers == .command && shortcut.keyLabel == section.key ? "" : section.key
        }
    }

    public func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem === quitItem { return canQuit() }
        guard let section = Self.section(of: menuItem) else { return true }
        let current = modes.current()
        menuItem.state = section == current ? .on : .off
        return current != nil
    }

    private func modeItem(_ section: FullSection) -> NSMenuItem {
        let item = NSMenuItem(title: section.name, action: #selector(chooseMode), keyEquivalent: section.key)
        item.target = self
        item.representedObject = section.rawValue
        item.image = NSImage(systemSymbolName: section.symbol, accessibilityDescription: nil)
        return item
    }

    private static func section(of item: NSMenuItem) -> FullSection? { (item.representedObject as? String).flatMap(FullSection.init) }

    @objc private func chooseMode(_ item: NSMenuItem) {
        if modes.current() != nil, let section = Self.section(of: item) { modes.choose(section) }
    }

    @objc private func quitApp() { quit() }
}
