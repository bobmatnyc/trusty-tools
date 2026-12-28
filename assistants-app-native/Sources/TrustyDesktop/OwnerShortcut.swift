import SwiftUI

/// The Apple shortcut that a request names in place of fields (#14459).
///
/// Why: the owner decides by what the card shows, so the card shows all of it, also what a font does not draw.
/// What: the server's `shortcut` on a stored request. The rules and limits are those of `prototype/chat/owner_requests.py`.
/// Test: `OwnerShortcutTests`.
struct OwnerShortcut: Codable, Equatable, Sendable {
    let name: String
    let text: String

    static let maxText = 4000
    /// Bytes of the output in the server's escaped form. The server takes 12 KiB; the rest is room for a newer Unicode table.
    static let maxLine = 12_000

    enum Result: String, Codable, Sendable, CaseIterable {
        case success, cancelled, failed, unknown
        var label: String {
            switch self {
            case .success: "Success"
            case .cancelled: "Cancelled"
            case .failed: "Failed"
            case .unknown: "Unknown: the device got no answer"
            }
        }
    }

    // MARK: What the eye would miss

    /// `text` with every character that shows as nothing, or that turns its neighbours around, written as ⟨U+202E⟩.
    static func shown(_ text: String) -> String {
        let all = Array(text.unicodeScalars)
        var out = String.UnicodeScalarView()
        for (i, mark) in all.enumerated() {
            if mark == "\n" || mark == "\t" || !isHidden(mark) || joinsEmoji(all, i) { out.append(mark) }
            else { out.append(contentsOf: "⟨U+\(String(format: "%04X", mark.value))⟩".unicodeScalars) }
        }
        return String(out)
    }

    private static func isHidden(_ mark: Unicode.Scalar) -> Bool {
        if refused(mark) || mark.properties.isDefaultIgnorableCodePoint { return true }
        return mark.properties.generalCategory == .spaceSeparator && mark != " "
    }

    /// The characters that the server escapes in an output and refuses in an offer.
    private static func refused(_ mark: Unicode.Scalar) -> Bool {
        switch mark.properties.generalCategory {
        case .control, .format, .lineSeparator, .paragraphSeparator, .surrogate, .privateUse, .unassigned: mark.value != 0x200D
        default: false
        }
    }

    /// A joiner between two emoji, or the sign after one that asks for its coloured form.
    private static func joinsEmoji(_ all: [Unicode.Scalar], _ i: Int) -> Bool {
        func emoji(_ at: Int) -> Bool {
            guard all.indices.contains(at) else { return false }
            return all[at].properties.isEmojiPresentation || (all[at].properties.isEmoji && all[at].value > 0x7F) || all[at].properties.isEmojiModifier
        }
        switch all[i].value {
        case 0x200D: return (emoji(i - 1) || (i > 0 && all[i - 1].value == 0xFE0F)) && emoji(i + 1)
        case 0xFE0F: return emoji(i - 1) || (i + 1 < all.count && all[i + 1].value == 0x20E3)
        default: return false
        }
    }

    // MARK: What the server takes back

    static func count(_ text: String) -> Int { text.unicodeScalars.count }

    static func fits(_ output: String) -> Bool { count(output) <= maxText && lineBytes(output) <= maxLine }

    /// The bytes of `output` as the server writes it into the turn (`_data_line`).
    static func lineBytes(_ output: String) -> Int {
        output.unicodeScalars.reduce(2) { sum, mark in
            switch mark {
            case "\"", "\\", "\n", "\r", "\t", "\u{8}", "\u{C}": sum + 2
            case "`", "<", ">": sum + 6
            default: sum + (refused(mark) ? (mark.value > 0xFFFF ? 12 : 6) : String(mark).utf8.count)
            }
        }
    }

    /// The longest start of `output` that fits, with a last line that says it is only a part.
    static func firstPart(of output: String) -> String {
        let note = "\n[Only the first part. The whole output has \(count(output)) characters.]"
        var characters = count(note), bytes = lineBytes(note), part = ""
        for next in output {
            let word = String(next)
            characters += count(word)
            bytes += lineBytes(word) - 2
            if characters > maxText || bytes > maxLine { break }
            part += word
        }
        return part + note
    }
}

/// The name and the whole text, as the owner must see them before a run; or the result after it.
/// Test: `OwnerShortcutTests`, pictures from `PhoneShortcutPictureTests`.
struct ShortcutRows: View {
    let rows: [(label: String, text: String)]

    nonisolated static let elsewhere = "Running on another device. If no result comes, dismiss this and ask again."

    nonisolated static func offer(_ shortcut: OwnerShortcut) -> [(label: String, text: String)] {
        let count = OwnerShortcut.count(shortcut.text)
        return [("Shortcut", OwnerShortcut.shown(shortcut.name)),
                (count == 0 ? "Text handed over" : "Text handed over (\(count) \(count == 1 ? "character" : "characters"))",
                 count == 0 ? "(none)" : OwnerShortcut.shown(shortcut.text))]
    }

    nonisolated static func result(_ values: [String: OwnerRequest.Value]?) -> [(label: String, text: String)] {
        func text(_ name: String) -> String { if case .text(let text)? = values?[name] { text } else { "" } }
        let result = OwnerShortcut.Result(rawValue: text("result")) ?? .unknown
        let output = text("output")
        return [("Result", result.label), ("Output", output.isEmpty ? "(none)" : OwnerShortcut.shown(output))]
    }

    var body: some View {
        ForEach(rows.indices, id: \.self) { i in
            VStack(alignment: .leading, spacing: 2) {
                Text(rows[i].label).font(.callout).foregroundStyle(Foundry.secondary)
                Text(verbatim: rows[i].text).fixedSize(horizontal: false, vertical: true)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityElement(children: .combine)
        }
    }
}
