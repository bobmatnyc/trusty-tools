import AppKit

/// Why: the insertion borrows the clipboard and gives it back.
/// What: reads and writes all items and all types of one pasteboard. The type
/// `org.nspasteboard.TransientType` asks clipboard managers not to keep the text.
/// Content stays on this Mac: Universal Clipboard would offer each dictation to the user's other devices.
/// Test: `allTypesOfAllItemsComeBack`, `theTextIsMarkedAsTransient`; on a private pasteboard.
@MainActor public final class PasteboardClipboard: Clipboard {
    public static let transientType = NSPasteboard.PasteboardType("org.nspasteboard.TransientType")
    private let pasteboard: NSPasteboard

    public init(_ pasteboard: NSPasteboard) { self.pasteboard = pasteboard }

    public var changeCount: Int { pasteboard.changeCount }

    public func content() -> ClipboardContent? {
        guard pasteboard.accessBehavior != .alwaysDeny else { return nil }
        let count = pasteboard.changeCount
        var items: ClipboardContent = []
        for item in pasteboard.pasteboardItems ?? [] {
            var types: [(type: String, data: Data)] = []
            for type in item.types {
                guard let data = item.data(forType: type) else { return nil }
                types.append((type.rawValue, data))
            }
            items.append(types)
        }
        // A pasteboard that says it has types but gives no items could not be put back.
        guard !items.isEmpty || pasteboard.types?.isEmpty != false else { return nil }
        return pasteboard.changeCount == count ? items : nil
    }

    public func writeTransient(_ text: String) -> Bool {
        let item = NSPasteboardItem()
        return item.setData(Data(), forType: Self.transientType) && write(text, as: item)
    }

    public func write(_ text: String) -> Bool { write(text, as: NSPasteboardItem()) }

    private func write(_ text: String, as item: NSPasteboardItem) -> Bool {
        guard item.setString(text, forType: .string) else { return false }
        pasteboard.prepareForNewContents(with: .currentHostOnly)
        return pasteboard.writeObjects([item])
    }

    public func restore(_ content: ClipboardContent) {
        pasteboard.prepareForNewContents(with: .currentHostOnly)
        let items = content.map { types in
            let item = NSPasteboardItem()
            for (type, data) in types { item.setData(data, forType: .init(type)) }
            return item
        }
        if !items.isEmpty { pasteboard.writeObjects(items) }
    }
}
