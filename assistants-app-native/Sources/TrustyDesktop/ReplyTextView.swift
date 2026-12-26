import SwiftUI

/// A reply on the Mac, iPhone and iPad (#14390), the same while it arrives and when it is opened again.
///
/// Why: both apps drew a reply as one `Text`, which has no hanging indent, separator or heading.
/// What: one view for each block. SwiftUI draws a block again only when its text changed. Every text has `wholeText()`.
/// Test: `ReplyMarkdownTests`; pictures from `ReplyMarkdownPictureTests`.
struct ReplyTextView: View {
    let text: String
    let streaming: Bool
    @State private var reader = Reader()

    var body: some View { ReplyBlocks(blocks: reader.read(text, streaming: streaming)) }

    /// Keeps the settled blocks between two updates; it is no source of truth, so nothing observes it.
    @MainActor private final class Reader {
        private var document = ReplyDocument()
        func read(_ text: String, streaming: Bool) -> [ReplyBlock] { document.update(text, streaming: streaming) }
    }
}

private struct ReplyBlocks: View {
    let blocks: [ReplyBlock]

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ForEach(blocks.indices, id: \.self) { i in ReplyBlockView(block: blocks[i], first: i == 0) }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct ReplyBlockView: View {
    let block: ReplyBlock
    let first: Bool
    @Environment(\.replyTextSize) private var size
    @ScaledMetric(relativeTo: .body) private var cellWidth: CGFloat = 220

    var body: some View {
        switch block {
        case .heading(let level, let text):
            InlineText(paragraphs: [text]).font(ReplyFont.heading(level, size: size))
                .foregroundStyle(level > 4 ? Foundry.secondary : Foundry.text)
                .accessibilityAddTraits(.isHeader).accessibilityHeading(Self.voiceOverLevel(level))
                .padding(.top, first ? 0 : level < 3 ? 10 : 4)
        case .paragraphs(let all): InlineText(paragraphs: all)
        case .verbatim(let text): Text(verbatim: text).wholeText()
        case .code(let text, note: let note):
            VStack(alignment: .leading, spacing: 6) {
                if !note.isEmpty { Text(verbatim: note).font(.caption).foregroundStyle(Foundry.secondary).wholeText() }
                Text(verbatim: text).wholeText()
            }
                .font(ReplyFont.code(size: size)).lineSpacing(2)
                .padding(10).frame(maxWidth: .infinity, alignment: .leading)
                .background(Foundry.raised, in: .rect(cornerRadius: 8))
        case .rule:
            Rectangle().fill(Foundry.border).frame(height: 1).padding(.vertical, 6).accessibilityHidden(true)
        case .quote(let blocks):
            ReplyBlocks(blocks: blocks).foregroundStyle(Foundry.secondary).padding(.leading, 14)
                .overlay(alignment: .leading) { Capsule().fill(Foundry.border).frame(width: 3) }
        case .list(let items): list(items)
        case .table(let rows): table(rows)
        }
    }

    private func list(_ items: [ReplyItem]) -> some View {
        // The widest marker sets one text edge for all items.
        let widest = items.map(\.marker).max { $0.count < $1.count } ?? "" // Digits and signs have about one width each.
        return VStack(alignment: .leading, spacing: 6) {
            ForEach(items.indices, id: \.self) { i in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(verbatim: widest).hidden()
                        .overlay(alignment: .trailing) { Text(verbatim: items[i].marker).foregroundStyle(Foundry.secondary).fixedSize() }
                        .monospacedDigit().fixedSize()
                    ReplyBlocks(blocks: items[i].blocks)
                }
            }
        }.padding(.leading, 4)
    }

    /// A table wider than the column scrolls sideways.
    private func table(_ rows: [[String]]) -> some View {
        ViewThatFits(in: .horizontal) {
            grid(rows)
            ScrollView(.horizontal) { grid(rows) }
        }.wholeText().background(Foundry.raised, in: .rect(cornerRadius: 8))
    }

    private func grid(_ rows: [[String]]) -> some View {
        Grid(alignment: .topLeading, horizontalSpacing: 14, verticalSpacing: 8) {
            ForEach(rows.indices, id: \.self) { i in
                GridRow {
                    ForEach(rows[i].indices, id: \.self) { j in
                        CellWidth(widest: size.map { $0 * 16 } ?? cellWidth) {
                            InlineText(paragraphs: [rows[i][j]]).fontWeight(i == 0 ? .semibold : nil)
                        }
                    }
                }
                if i < rows.count - 1 { Rectangle().fill(Foundry.border).frame(height: 1).gridCellUnsizedAxes(.horizontal).accessibilityHidden(true) }
            }
        }
        .padding(10)
    }

    private static func voiceOverLevel(_ level: Int) -> AccessibilityHeadingLevel {
        [.h1, .h2, .h3, .h4, .h5, .h6][min(max(level, 1), 6) - 1]
    }
}

/// A table cell as wide as its text, at most `widest`; longer text wraps there. It never gets narrower than that,
/// so a table that does not fit is seen as such.
private struct CellWidth: Layout {
    let widest: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let cell = subviews.first else { return .zero }
        let whole = cell.sizeThatFits(.unspecified)
        return whole.width <= widest ? whole : cell.sizeThatFits(.init(width: widest, height: nil))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        subviews.first?.place(at: bounds.origin, proposal: .init(width: bounds.width, height: bounds.height))
    }
}

private extension View {
    /// Takes the full height at its width. A stack that divides its height among nested stacks can offer a text less than
    /// it needs, and the text then ends in "…".
    func wholeText() -> some View { fixedSize(horizontal: false, vertical: true) }
}

/// Neighbouring paragraphs in one `Text`. A growing reply formats only the paragraph that changed.
private struct InlineText: View {
    let paragraphs: [String]
    @State private var cache = Cache()

    var body: some View { Text(cache.formatted(paragraphs)).wholeText() }

    @MainActor private final class Cache {
        private var done: [(source: String, text: AttributedString)] = []

        func formatted(_ paragraphs: [String]) -> AttributedString {
            var all = AttributedString()
            for (i, source) in paragraphs.enumerated() {
                if i >= done.count { done.append((source, ReplyInline.formatted(source))) }
                else if done[i].source != source { done[i] = (source, ReplyInline.formatted(source)) }
                if i > 0 { all.append(AttributedString("\n\n")) }
                all.append(done[i].text)
            }
            return all
        }
    }
}

enum ReplyFont {
    static func heading(_ level: Int, size: CGFloat?) -> Font {
        #if os(macOS)
        let scale: CGFloat = level == 1 ? 1.5 : level == 2 ? 1.3 : level == 3 ? 1.15 : 1
        return Font(DesktopText.native(size: (size ?? DesktopText.pointSize(step: 0)) * scale)).weight(.semibold)
        #else
        let style: Font.TextStyle = level == 1 ? .title : level == 2 ? .title2 : level == 3 ? .title3 : .body
        return .system(style).weight(.semibold)
        #endif
    }

    static func code(size: CGFloat?) -> Font {
        #if os(macOS)
        return .system(size: (size ?? DesktopText.pointSize(step: 0)) * 0.9, design: .monospaced)
        #else
        return .system(.callout, design: .monospaced)
        #endif
    }
}

private struct ReplyTextSizeKey: EnvironmentKey { static let defaultValue: CGFloat? = nil }

extension EnvironmentValues {
    /// The Mac's chosen text size in points. The iPhone and iPad use the text styles of the system.
    var replyTextSize: CGFloat? {
        get { self[ReplyTextSizeKey.self] }
        set { self[ReplyTextSizeKey.self] = newValue }
    }
}
