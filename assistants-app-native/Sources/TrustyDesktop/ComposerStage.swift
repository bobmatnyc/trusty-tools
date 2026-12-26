import SwiftUI

/// Why: a click on the message box opens a larger centred editor (#12453). The composer is moved, never
/// rebuilt, so its text view, caret, undo, attachments and voice state are the same objects throughout.
/// What: lays out the chat, a scrim and the composer. At rest the composer sits under the chat; opened, it
/// is centred over the window and the chat keeps the size it had, so the transcript does not move.
/// Test: `ComposerEditorTests`, `PhoneComposerEditorTests`.
struct ComposerStage: Layout {
    let expanded: Bool
    /// Window width to the left of this view (the Mac sidebar), so the editor centres on the window.
    var leading: CGFloat = 0
    /// The composer's own width at rest inside a given chat width.
    let restingWidth: (CGFloat) -> CGFloat

    static let margin: CGFloat = 8
    static let widest: CGFloat = 1100
    /// Never smaller than the box at rest: up to `widest` across, and beyond that only as wide as the box itself.
    static func openSize(resting: CGSize, window: CGSize) -> CGSize {
        CGSize(width: max(resting.width, min(widest, window.width - 2 * margin)),
               height: min(window.height - 2 * margin, max(380, window.height * 0.55, resting.height + 160)))
    }

    struct Cache { var restingHeight: CGFloat = 64 }
    func makeCache(subviews: Subviews) -> Cache { Cache() }
    // Keep the resting height while the editor is open; the default would rebuild the cache.
    func updateCache(_ cache: inout Cache, subviews: Subviews) {}

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout Cache) -> CGSize {
        proposal.replacingUnspecifiedDimensions(by: CGSize(width: 600, height: 400))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout Cache) {
        guard subviews.count == 3 else { return }
        if !expanded {
            cache.restingHeight = subviews[2].sizeThatFits(.init(width: bounds.width, height: nil)).height
        }
        let rest = min(bounds.height, cache.restingHeight)
        subviews[0].place(at: bounds.origin, proposal: .init(width: bounds.width, height: bounds.height - rest))
        let window = CGRect(x: bounds.minX - leading, y: bounds.minY, width: bounds.width + leading, height: bounds.height)
        subviews[1].place(at: window.origin, proposal: .init(window.size))
        if expanded {
            let size = Self.openSize(resting: CGSize(width: restingWidth(bounds.width), height: rest), window: window.size)
            subviews[2].place(at: CGPoint(x: window.midX, y: window.midY), anchor: .center, proposal: .init(size))
        } else {
            subviews[2].place(at: CGPoint(x: bounds.minX, y: bounds.maxY - rest), proposal: .init(width: bounds.width, height: rest))
        }
    }
}

/// The attach button, the text field and the controls: one row at rest, the field above the buttons when opened.
struct ComposerRow: Layout {
    let expanded: Bool
    let spacing: CGFloat

    private func measure(_ width: CGFloat, _ subviews: Subviews) -> (attach: CGSize, controls: CGSize, field: CGFloat) {
        let attach = subviews[0].sizeThatFits(.unspecified)
        var controls = subviews[2].sizeThatFits(.unspecified)
        let room = max(0, width - attach.width - 2 * spacing)
        if controls.width > room - 80 { controls = subviews[2].sizeThatFits(.init(width: max(0, room - 80), height: nil)) }
        return (attach, controls, expanded ? width : max(0, room - controls.width))
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? 720
        let part = measure(width, subviews)
        let buttons = max(part.attach.height, part.controls.height)
        if expanded { return CGSize(width: width, height: max(buttons + spacing + 24, proposal.height ?? 320)) }
        let field = subviews[1].sizeThatFits(.init(width: part.field, height: nil))
        return CGSize(width: width, height: max(buttons, field.height))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let part = measure(bounds.width, subviews)
        subviews[0].place(at: CGPoint(x: bounds.minX, y: bounds.maxY), anchor: .bottomLeading, proposal: .init(part.attach))
        subviews[2].place(at: CGPoint(x: bounds.maxX, y: bounds.maxY), anchor: .bottomTrailing, proposal: .init(part.controls))
        if expanded {
            let height = bounds.height - max(part.attach.height, part.controls.height) - spacing
            subviews[1].place(at: bounds.origin, proposal: .init(width: part.field, height: max(0, height)))
        } else {
            subviews[1].place(at: CGPoint(x: bounds.minX + part.attach.width + spacing, y: bounds.maxY),
                              anchor: .bottomLeading, proposal: .init(width: part.field, height: nil))
        }
    }
}

/// Covers the chat while the editor is open. A tap on it closes the editor.
struct ComposerScrim: View {
    let shown: Bool
    let close: () -> Void
    var body: some View {
        Button(action: close) { Color.black.opacity(shown ? 0.38 : 0).contentShape(Rectangle()) }
            .buttonStyle(ScrimStyle())
            .focusable(false)
            .allowsHitTesting(shown)
            .accessibilityHidden(true)
    }
}

/// No pressed or hover look.
private struct ScrimStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View { configuration.label }
}

struct ComposerHeader: View {
    let title: String
    let close: () -> Void
    var body: some View {
        HStack {
            Text(title).font(.headline).foregroundStyle(Foundry.text).lineLimit(1).accessibilityAddTraits(.isHeader)
            Spacer()
            Button(action: close) {
                Image(systemName: "xmark").font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Foundry.secondary).frame(width: 44, height: 44).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityLabel("Close editor").help("Close editor (Esc)")
        }
    }
}
