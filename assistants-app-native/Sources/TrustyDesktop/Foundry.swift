import SwiftUI

/// Centers a chat column with half the side margins of the original capped column.
struct ChatColumn: Layout {
    let referenceWidth: CGFloat
    var minimumInset: CGFloat = 0

    func contentWidth(in width: CGFloat) -> CGFloat {
        let inset = max(minimumInset, (width - referenceWidth) / 4)
        return max(0, width - 2 * inset)
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let child = subviews.first else { return .zero }
        let width = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? referenceWidth
        let size = child.sizeThatFits(.init(width: contentWidth(in: width), height: proposal.height))
        return CGSize(width: width, height: size.height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        subviews.first?.place(at: CGPoint(x: bounds.midX, y: bounds.minY), anchor: .top,
                              proposal: .init(width: contentWidth(in: bounds.width), height: bounds.height))
    }
}

/// Light and Night Shift values from the TA web app's /design/tokens.css.
enum Foundry {
    static let canvas = adaptive(0xf5efe7, 0x201612)
    static let card = adaptive(0xfffdf9, 0x2b1c12)
    static let raised = adaptive(0xefe6d8, 0x382513)
    static let text = adaptive(0x2b1c12, 0xf0e7d8)
    static let secondary = adaptive(0x6e5843, 0xcbb69c)
    static let inverse = adaptive(0xffffff, 0x201612)
    static let accent = adaptive(0xb7410e, 0xd97742)
    static let border = adaptive(0xd8c9b4, 0x46311f)
    static let sidebar = adaptive(0x2b1c12, 0x171009)
    static let sidebarText = adaptive(0xe6d8c8, 0xe6d8c8)
    static let sidebarSelection = adaptive(0x46311f, 0x382513)
    static let sidebarAccent = adaptive(0xe9b98a, 0xe9b98a)

    private static func adaptive(_ light: Int, _ dark: Int) -> Color {
        #if os(macOS)
        return Color(nsColor: NSColor(name: nil) { appearance in
            let rgb = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
            return NSColor(srgbRed: CGFloat(rgb >> 16) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
                           blue: CGFloat(rgb & 255) / 255, alpha: 1)
        })
        #else
        return Color(uiColor: UIColor { traits in
            let rgb = traits.userInterfaceStyle == .dark ? dark : light
            return UIColor(red: CGFloat(rgb >> 16) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
                           blue: CGFloat(rgb & 255) / 255, alpha: 1)
        })
        #endif
    }
}


struct ReplyWork: View {
    let message: Message

    private func duration(_ ms: Int) -> String {
        let seconds = max(0, ms) / 1000
        if seconds == 0 { return "<1s" }
        if seconds < 60 { return "\(seconds)s" }
        return "\(seconds / 60)m \(seconds % 60)s"
    }

    var body: some View {
        let steps = message.steps.compactMap { step in
            step.label.map { label in label + (step.ms.map { " · " + duration($0) } ?? "") }
        }
        let title = message.workedMS.map { "Worked for " + duration($0) }
        let tools = message.steps.filter { $0.kind == "tool" }.count
        let delegations = message.steps.filter { $0.kind == "delegation" || $0.kind == "handoff" }.count
        let summary = [title,
                       tools == 0 ? nil : String(tools) + (tools == 1 ? " tool call" : " tool calls"),
                       delegations == 0 ? nil : String(delegations) + (delegations == 1 ? " delegation" : " delegations")]
            .compactMap { $0 }.joined(separator: " · ")
        Group {
            if tools > 0 || delegations > 0 {
                DisclosureGroup(summary.isEmpty ? "Activity" : summary) {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(steps.indices, id: \.self) { Text(verbatim: steps[$0]) }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }.font(.caption).foregroundStyle(Foundry.secondary)
    }
}

struct ConversationLoadingView: View {
    let directory: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if directory {
                RoundedRectangle(cornerRadius: 5).fill(Foundry.border).frame(width: 150, height: 16)
            }
            HStack {
                Spacer(minLength: 40)
                RoundedRectangle(cornerRadius: 15).fill(Foundry.raised).frame(maxWidth: 250).frame(height: 44)
            }
            VStack(alignment: .leading, spacing: 6) {
                RoundedRectangle(cornerRadius: 3).fill(Foundry.border).frame(maxWidth: 360).frame(height: 9)
                RoundedRectangle(cornerRadius: 3).fill(Foundry.border).frame(maxWidth: 185).frame(height: 9)
            }
            Spacer(minLength: 0)
        }
        .frame(maxWidth: 720, maxHeight: .infinity, alignment: .topLeading)
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(directory ? "Loading conversations" : "Loading messages")
    }
}

struct ReplyClock: View {
    let start: ContinuousClock.Instant
    let status: String
    var canStop = true
    var stopLabel = "Stop reply"
    let stop: () -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: reduceMotion ? 1 : 1.0 / 30)) { _ in
            let elapsed = start.duration(to: .now).components
            let seconds = Double(elapsed.seconds) + Double(elapsed.attoseconds) / 1e18
            let clock = String(format: "%d:%02d", Int(seconds) / 60, Int(seconds) % 60)
            Button(action: stop) {
                ZStack {
                    Circle().strokeBorder(Foundry.border, lineWidth: 2)
                    Circle().inset(by: 1).trim(from: 0, to: 0.28)
                        .stroke(Foundry.accent, style: StrokeStyle(lineWidth: 2, lineCap: .round))
                        .rotationEffect(.degrees(reduceMotion ? -90 : seconds * 220 - 90))
                    Image(systemName: "stop.fill").font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Foundry.accent)
                }.frame(width: 36, height: 36).frame(width: 44, height: 44)
            }
            .buttonStyle(.plain)
            .disabled(!canStop)
            .accessibilityLabel(canStop ? stopLabel : status)
            .accessibilityValue(status + ", " + clock)
            .help(status + " · " + clock)
        }
    }
}
