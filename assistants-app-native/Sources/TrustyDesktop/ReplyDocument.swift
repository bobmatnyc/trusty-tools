import Foundation

/// The blocks of one reply while it grows (#14390).
///
/// Why: a streamed reply changes about twelve times a second, and must end as the saved one opens.
/// What: a block that a complete later line has ended is settled and never read again; each update parses only
/// the text after the last settled block. `linesRead` counts that work for the test. While streaming, a last line
/// of nothing but marks waits for its next letters, and open emphasis is closed; both only in what is shown.
/// Test: `ReplyMarkdownTests.testAReplyInPiecesEndsAsTheSavedOne`, `testAnUpdateReadsOnlyTheEnd`.
struct ReplyDocument {
    private var settledText = ""
    private var settled: [ReplyBlock] = []
    private(set) var linesRead = 0

    mutating func update(_ text: String, streaming: Bool) -> [ReplyBlock] {
        if !text.utf8.starts(with: settledText.utf8) { (settledText, settled) = ("", []) }
        let start = text.utf8.index(text.startIndex, offsetBy: settledText.utf8.count)
        var lines = ReplyMarkdown.lines(of: text[start...])
        linesRead += lines.count
        let complete = lines.count - 1
        if streaming, let last = lines.last, ReplyInline.onlyMarks(last) { lines.removeLast() }
        var found = ReplyMarkdown.parse(lines)
        // One complete line more than the block's first: a table begins only with its second line.
        if let open = found.lastIndex(where: { $0.line + 1 < complete }), open > 0 {
            settled += found[..<open].map { $0.block }
            settledText = String(text[..<lines[found[open].line].startIndex])
            found.removeFirst(open)
        }
        var tail = found.map { $0.block }
        if streaming, let last = tail.popLast() { tail.append(ReplyInline.closed(last)) }
        return ReplyMarkdown.merged(settled + tail)
    }
}

/// The inline Markdown of a reply: bold, italic, links and code, by Foundation's parser.
enum ReplyInline {
    static func formatted(_ text: String) -> AttributedString {
        (try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
            ?? AttributedString(text)
    }

    /// `#`, `--`, `` `` ``, `1.` or `|--`: what the line becomes is not known before more of it arrives.
    static func onlyMarks(_ line: Substring) -> Bool {
        let marks = line.filter { !$0.isWhitespace }
        if marks.isEmpty { return false }
        if marks.allSatisfy({ "#-*_`~>+•|:".contains($0) }) { return true }
        return marks.count <= 3 && marks.dropLast().allSatisfy(\.isNumber) && (marks.last == "." || marks.last == ")")
    }

    static func closed(_ block: ReplyBlock) -> ReplyBlock {
        switch block {
        case .heading(let level, let text): return .heading(level: level, text: closed(text))
        case .paragraphs(var all):
            if let last = all.popLast() { all.append(closed(last)) }
            return .paragraphs(all)
        case .quote(var inner):
            if let last = inner.popLast() { inner.append(closed(last)) }
            return .quote(inner)
        case .list(var items):
            if var item = items.popLast() {
                if let last = item.blocks.popLast() { item.blocks.append(closed(last)) }
                items.append(item)
            }
            return .list(items)
        case .code, .rule, .table, .verbatim: return block
        }
    }

    /// Closes inline code or bold that has only begun, so its marks do not show and then go.
    static func closed(_ text: String) -> String {
        let code = text.components(separatedBy: "`")
        if code.count.isMultiple(of: 2) { return code.last == "" ? String(text.dropLast()) : text + "`" }
        let prose = stride(from: 0, to: code.count, by: 2).map { code[$0] }.joined(separator: "`")
        let bold = prose.components(separatedBy: "**")
        guard bold.count.isMultiple(of: 2), let rest = bold.last else { return text }
        if rest.isEmpty { return text.hasSuffix("**") ? String(text.dropLast(2)) : text }
        guard rest.first?.isWhitespace == false else { return text }
        var open = text
        if open.hasSuffix("*") { open.removeLast() } // The first half of the closing mark.
        while open.last?.isWhitespace == true { open.removeLast() }
        return open + "**"
    }
}
