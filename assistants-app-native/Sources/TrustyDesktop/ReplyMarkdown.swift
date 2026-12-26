import Foundation

/// One block of a reply (#14390). Text still holds its inline Markdown; `ReplyInline` formats it.
indirect enum ReplyBlock: Equatable, Sendable {
    case heading(level: Int, text: String)
    /// Neighbouring paragraphs stay in one block, so one selection can span them.
    case paragraphs([String])
    /// `note` is the text after the opening marks when it is more than a language name.
    case code(String, note: String = "")
    case rule
    case list([ReplyItem])
    case quote([ReplyBlock])
    /// The first row is the header.
    case table([[String]])
    /// Text shown exactly as received.
    case verbatim(String)
}

struct ReplyItem: Equatable, Sendable {
    let marker: String
    var blocks: [ReplyBlock]
}

/// Cuts a reply into blocks; Foundation's inline parser, used before for the whole reply, formats their text.
///
/// Why: that parser leaves headings, rules and lists as text, and Foundation's full parser joins single line
/// breaks and makes a heading of a text line above `---`.
/// What: one pass over lines. A line break stays a line break. From a line that starts with "Pending action "
/// on, the text stays as received, as on the web page: the owner must see it as written before a yes.
/// Test: `ReplyMarkdownTests`.
enum ReplyMarkdown {
    static let deepest = 8

    static func lines(of text: Substring) -> [Substring] {
        text.split(omittingEmptySubsequences: false) { $0 == "\n" || $0 == "\r\n" }
    }

    /// The blocks and the line each one starts at.
    static func parse(_ lines: [Substring], depth: Int = 0) -> [(line: Int, block: ReplyBlock)] {
        var found: [(line: Int, block: ReplyBlock)] = []
        let end = depth == 0 ? lines.firstIndex { $0.hasPrefix("Pending action ") } ?? lines.count : lines.count
        var i = 0
        while i < end {
            let first = i
            if blank(lines[i]) { i += 1; continue }
            if depth >= deepest {
                found.append((first, .paragraphs([joined(lines[i..<end])])))
                i = end
            } else if let fence = Fence(lines[i]) {
                i += 1
                let body = i
                while i < end, !fence.closes(lines[i]) { i += 1 }
                found.append((first, .code(joined(lines[body..<i].map { dedent($0, by: fence.indent) }[...]), note: fence.note)))
                if i < end { i += 1 }
            } else if let (level, text) = heading(lines[i]) {
                found.append((first, .heading(level: level, text: text)))
                i += 1
            } else if isRule(lines[i]) {
                found.append((first, .rule))
                i += 1
            } else if isQuote(lines[i]), !quotesFigure(lines[i]) {
                var inner: [Substring] = []
                while i < end, isQuote(lines[i]) {
                    let rest = lines[i].drop { $0 == " " }.dropFirst()
                    inner.append(rest.first == " " ? rest.dropFirst() : rest)
                    i += 1
                }
                found.append((first, .quote(blocks(inner, depth: depth + 1))))
            } else if Marker(lines[i]) != nil {
                found.append((first, .list(items(lines, &i, end, depth: depth))))
            } else if startsTable(lines, i, end) {
                var rows = [cells(lines[i])]
                i += 2
                while i < end, !blank(lines[i]), lines[i].contains("|") { rows.append(cells(lines[i])); i += 1 }
                found.append((first, .table(rows)))
            } else {
                i += 1
                while i < end, !blank(lines[i]), !interrupts(lines, i, end) { i += 1 }
                found.append((first, .paragraphs([joined(lines[first..<i])])))
            }
        }
        if end < lines.count { found.append((end, .verbatim(joined(lines[end...])))) }
        return found
    }

    static func blocks(_ lines: [Substring], depth: Int = 0) -> [ReplyBlock] {
        merged(parse(lines, depth: depth).map { $0.block })
    }

    static func merged(_ blocks: [ReplyBlock]) -> [ReplyBlock] {
        blocks.reduce(into: []) { all, next in
            if case .paragraphs(let more) = next, case .paragraphs(let before)? = all.last {
                all[all.count - 1] = .paragraphs(before + more)
            } else { all.append(next) }
        }
    }

    /// The items of the list that starts at `i`. Two more spaces than the marker's own are enough to belong to an
    /// item, because models often indent less than CommonMark asks.
    private static func items(_ lines: [Substring], _ i: inout Int, _ end: Int, depth: Int) -> [ReplyItem] {
        var items: [ReplyItem] = []
        var ones = 0
        while i < end, !isRule(lines[i]), let marker = Marker(lines[i]) {
            var shown = marker.written
            if marker.number != nil {
                // "1. 1. 1." counts up, any other number stays as written. An item's number depends only on the
                // items above it, so it never changes when more of the list arrives.
                if shown.dropLast() == "1", ones >= 0 {
                    ones += 1
                    shown = "\(ones)\(shown.suffix(1))"
                } else { ones = -1 }
            } else if !startsWithFigure(marker.text.drop { "*_`~".contains($0) }) { shown = "•" }
            var inner = [marker.text]
            var strip = marker.width
            i += 1
            while i < end {
                let line = lines[i]
                if blank(line) {
                    // A blank line belongs to the item only when the item goes on after it.
                    guard let next = (i..<end).first(where: { !blank(lines[$0]) }), indent(lines[next]) >= marker.indent + 2
                    else { break }
                    inner += Array(repeating: "", count: next - i)
                    i = next
                } else if indent(line) >= marker.indent + 2 {
                    strip = min(strip, indent(line))
                    inner.append(dedent(line, by: strip))
                    i += 1
                } else if !blank(inner[inner.count - 1]), !interrupts(lines, i, end), Marker(line) == nil, line.first != "+" {
                    inner.append(line.drop { $0 == " " || $0 == "\t" }) // The item's text goes on without an indent.
                    i += 1
                } else { break }
            }
            items.append(ReplyItem(marker: shown, blocks: blocks(inner, depth: depth + 1)))
            if let next = (i..<end).first(where: { !blank(lines[$0]) }), !isRule(lines[next]), Marker(lines[next]) != nil { i = next }
        }
        return items
    }

    /// Whether a line ends the paragraph above it. Only a list that starts with 1 does: "in / 1986. We" is prose.
    private static func interrupts(_ lines: [Substring], _ i: Int, _ end: Int) -> Bool {
        if Fence(lines[i]) != nil || heading(lines[i]) != nil || isRule(lines[i]) { return true }
        // Below a "> 5" that stayed text, the next ">" lines stay text too.
        if isQuote(lines[i]) { return !quotesFigure(lines[i]) && !isQuote(lines[i - 1]) }
        if let marker = Marker(lines[i]) { return marker.number.map { $0 == 1 } ?? true }
        return startsTable(lines, i, end)
    }

    // MARK: Lines

    static func blank(_ line: Substring) -> Bool { line.allSatisfy(\.isWhitespace) }
    private static func joined(_ lines: ArraySlice<Substring>) -> String { lines.joined(separator: "\n") }

    static func indent(_ line: Substring) -> Int {
        line.prefix { $0 == " " || $0 == "\t" }.reduce(0) { $0 + ($1 == "\t" ? 4 : 1) }
    }

    private static func dedent(_ line: Substring, by columns: Int) -> Substring {
        var line = line, left = columns
        while left > 0, let mark = line.first, mark == " " || mark == "\t" {
            line = line.dropFirst()
            left -= mark == "\t" ? 4 : 1
        }
        return line
    }

    private static func heading(_ line: Substring) -> (Int, String)? {
        let rest = line.drop { $0 == " " }
        let marks = rest.prefix { $0 == "#" }.count
        let after = rest.dropFirst(marks)
        guard (1...6).contains(marks), after.first == " " || after.first == "\t" else { return nil }
        var text = after.trimmingCharacters(in: .whitespaces)
        // "## Title ##": closing marks go, "C#" stays.
        let closing = text.reversed().prefix { $0 == "#" }.count
        let title = text.dropLast(closing)
        if closing > 0, title.last == " " { text = title.trimmingCharacters(in: .whitespaces) }
        return text.isEmpty || text.allSatisfy { $0 == "#" } ? nil : (marks, text)
    }

    static func isRule(_ line: Substring) -> Bool {
        let marks = line.filter { !$0.isWhitespace }
        guard marks.count >= 3, let mark = marks.first, "-*_".contains(mark) else { return false }
        return marks.allSatisfy { $0 == mark }
    }

    /// ">= 5" and ">$100" are comparisons, not quotes.
    private static func isQuote(_ line: Substring) -> Bool {
        let rest = line.drop { $0 == " " }
        guard rest.first == ">" else { return false }
        return rest.dropFirst().first.map { $0 == ">" || $0.isWhitespace } ?? true
    }

    /// "> 5 people": a quote does not start here, but a running one may go on.
    private static func quotesFigure(_ line: Substring) -> Bool {
        startsWithFigure(line.drop { $0 == " " }.dropFirst().drop { $0 == " " || $0 == "\t" })
    }

    private static func startsWithFigure(_ text: Substring) -> Bool {
        text.first.map { $0.isNumber || $0.isCurrencySymbol } ?? false
    }

    private struct Marker {
        let indent: Int
        /// Columns up to the item's text.
        let width: Int
        /// nil for a bullet.
        var number: Int?
        /// The marker with its own digits and sign: "-", "01.", "2)".
        let written: String
        let text: Substring

        init?(_ line: Substring) {
            indent = ReplyMarkdown.indent(line)
            let rest = line.drop { $0 == " " || $0 == "\t" }
            var size = 1
            guard let first = rest.first else { return nil }
            if !"-*•".contains(first) {
                let digits = rest.prefix { $0.isASCII && $0.isNumber }
                guard digits.count <= 9, let value = Int(digits), let end = rest.dropFirst(digits.count).first,
                      end == "." || end == ")" else { return nil }
                number = value
                size = digits.count + 1
            }
            written = String(rest.prefix(size))
            let after = rest.dropFirst(size)
            text = after.drop { $0 == " " || $0 == "\t" }
            guard after.first == " " || after.first == "\t", !text.isEmpty else { return nil }
            width = indent + size + 1
        }
    }

    private struct Fence {
        let mark: Character
        let count: Int
        let indent: Int
        var note = ""

        init?(_ line: Substring) {
            indent = ReplyMarkdown.indent(line)
            let rest = line.drop { $0 == " " || $0 == "\t" }
            guard let first = rest.first, first == "`" || first == "~" else { return nil }
            mark = first
            count = rest.prefix { $0 == first }.count
            // "```a```" on one line is inline code.
            guard count >= 3, first == "~" || !rest.dropFirst(count).contains("`") else { return nil }
            let info = rest.dropFirst(count).trimmingCharacters(in: .whitespaces)
            if info.contains(where: \.isWhitespace) { note = info }
        }

        func closes(_ line: Substring) -> Bool {
            let rest = line.drop { $0 == " " || $0 == "\t" }
            let marks = rest.prefix { $0 == mark }.count
            return marks >= count && ReplyMarkdown.blank(rest.dropFirst(marks))
        }
    }

    // MARK: Tables

    private static func startsTable(_ lines: [Substring], _ i: Int, _ end: Int) -> Bool {
        guard i + 1 < end, lines[i].contains("|"), lines[i + 1].contains("|") else { return false }
        let marks = cells(lines[i + 1])
        return marks.count == cells(lines[i]).count
            && marks.allSatisfy { $0.contains("-") && $0.allSatisfy { "-: ".contains($0) } }
    }

    /// The cells of a row; a `|` in inline code or after a backslash is text.
    private static func cells(_ line: Substring) -> [String] {
        let row = line.trimmingCharacters(in: .whitespaces)
        let hasCode = row.filter { $0 == "`" }.count.isMultiple(of: 2)
        var cells = [""], code = false, escaped = false
        for mark in row {
            if escaped {
                cells[cells.count - 1] += mark == "|" ? "|" : "\\" + String(mark)
                escaped = false
            } else if mark == "\\", !code { escaped = true }
            else if mark == "|", !code { cells.append("") }
            else {
                if mark == "`", hasCode { code.toggle() }
                cells[cells.count - 1].append(mark)
            }
        }
        if escaped { cells[cells.count - 1] += "\\" }
        cells = cells.map { $0.trimmingCharacters(in: .whitespaces) }
        if row.hasPrefix("|") { cells.removeFirst() }
        if cells.count > 1, cells.last == "" { cells.removeLast() }
        return cells
    }
}
