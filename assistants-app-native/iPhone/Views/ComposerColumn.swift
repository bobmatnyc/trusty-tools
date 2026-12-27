import SwiftUI

/// Why: the opened editor starts small and may get very little height, as on an iPhone on its side with the keyboard.
/// Send and the attachments must stay on the screen then.
/// What: header, notes and the row of the message box, one under the other. At rest it is a plain stack. Opened, the row
/// keeps its least height, the notes scroll in what is left, and where the header has no line of its own its X goes beside the notes.
/// Test: `PhoneComposerHeightTests`.
struct ComposerColumn: Layout {
    enum Part: LayoutValueKey { case header, notes, row; static let defaultValue = Part.row }
    struct Heights: Equatable { var beside = false; var notes: CGFloat = 0; var row: CGFloat = 0 }

    let expanded: Bool
    static let spacing: CGFloat = 4
    /// One line of attachments, the first thing in the notes.
    static let files: CGFloat = 50
    static let button: CGFloat = 44

    /// How `total` is shared. A height of 0 is a part that is not there; `row` is what the row wants, `least` what it needs.
    static func share(_ total: CGFloat, header: CGFloat, notes: CGFloat, row: CGFloat, least: CGFloat) -> Heights {
        let fixed = (header > 0 ? header + spacing : 0) + (notes > 0 ? spacing : 0)
        let text = max(least, min(row, total / 2))
        let shown = min(notes, max(files, total - fixed - text))
        if total - fixed - shown >= least { return Heights(notes: shown, row: total - fixed - shown) }
        let band = min(max(header > 0 ? button : 0, notes), max(0, total - spacing - least))
        return Heights(beside: true, notes: band, row: max(least, total - spacing - band))
    }

    private func parts(_ subviews: Subviews) -> (header: LayoutSubview?, notes: LayoutSubview?, row: LayoutSubview?) {
        func part(_ one: Part) -> LayoutSubview? { subviews.first { $0[Part.self] == one } }
        return (part(.header), part(.notes), part(.row))
    }

    private func ideal(_ view: LayoutSubview?, _ width: CGFloat) -> CGFloat { view?.sizeThatFits(.init(width: width, height: nil)).height ?? 0 }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? 720
        let part = parts(subviews)
        let heights = [part.header, part.notes, part.row].map { ideal($0, width) }.filter { $0 > 0 }
        let whole = heights.reduce(0, +) + Self.spacing * CGFloat(max(0, heights.count - 1))
        guard expanded, let height = proposal.height, height.isFinite else { return CGSize(width: width, height: whole) }
        return CGSize(width: width, height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let part = parts(subviews), width = bounds.width
        let header = ideal(part.header, width), notes = ideal(part.notes, width), row = ideal(part.row, width)
        var share = Heights(notes: notes, row: row)
        if expanded {
            let least = part.row?.sizeThatFits(.init(width: width, height: 0)).height ?? 0
            share = Self.share(bounds.height, header: header, notes: notes, row: row, least: least)
        }
        var top = bounds.minY
        if share.beside {
            let close = part.header?.sizeThatFits(.init(width: 0, height: nil)).width ?? 0
            part.header?.place(at: CGPoint(x: bounds.maxX, y: top), anchor: .topTrailing, proposal: .init(width: close, height: Self.button))
            part.notes?.place(at: CGPoint(x: bounds.minX, y: top), proposal: .init(width: max(0, width - close - Self.spacing), height: share.notes))
            top += share.notes + Self.spacing
        } else {
            if header > 0 {
                part.header?.place(at: CGPoint(x: bounds.minX, y: top), proposal: .init(width: width, height: header))
                top += header + Self.spacing
            }
            if notes > 0 {
                part.notes?.place(at: CGPoint(x: bounds.minX, y: top), proposal: .init(width: width, height: share.notes))
                top += share.notes + Self.spacing
            }
        }
        part.row?.place(at: CGPoint(x: bounds.minX, y: top), proposal: .init(width: width, height: share.row))
    }
}

extension View {
    /// #14464: from iOS 26 a scroll view near the top of the window blurs its edge, and the files beside the X could not be read.
    @ViewBuilder func sharpAtTheEdges() -> some View {
        if #available(iOS 26.0, *) { scrollEdgeEffectHidden(true, for: .all) } else { self }
    }
}
