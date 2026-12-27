import SwiftUI

/// The graph as a second view of an entry page (#14439).
///
/// Why: a drawing shows at a glance what an entry is related to, and a tap goes on from there.
/// What: it draws what the entry page has loaded and reads nothing of its own; a tap is one more step of the same way
/// (`OKGBrowser.follow`), so the way back, the lock and a change of the assistant are those of the pages. After a refusal
/// the entry page stands in its place; after a failed connection the graph stays and says so under it.
/// Test: `PhoneOKGGraphTests`, `PhoneOKGGraphPictureTests`. VoiceOver needs a hand check.
struct OKGGraphPage: View {
    let browser: OKGBrowser
    let state: OKGEntryState
    @Environment(\.dynamicTypeSize) private var textSize

    enum Content: Equatable { case nothing, loading, problem(OKGProblem), graph(OKGGraph) }

    static func content(_ browser: OKGBrowser, _ state: OKGEntryState) -> Content {
        if browser.ended { return .nothing }
        guard state.shown != nil else {
            if let problem = state.problem { return .problem(problem) }
            return state.loading ? .loading : .nothing
        }
        if state.links.items.isEmpty {
            if let problem = state.links.problem { return .problem(problem) }
            if state.links.loading { return .loading }
        }
        return .graph(OKGGraph(state.links.items, total: state.links.total))
    }

    /// Three columns need room; larger text needs the whole width.
    static func wide(_ width: CGFloat, _ size: DynamicTypeSize) -> Bool { width >= 700 && !size.isAccessibilitySize }

    var body: some View {
        GeometryReader { area in
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Button("Show the entry and its list", systemImage: "list.bullet") { browser.graph = false }.frame(minHeight: 44)
                    switch Self.content(browser, state) {
                    case .nothing: EmptyView()
                    case .loading: ProgressView("Loading relations…")
                    case .problem(let problem):
                        OKGNotice(problem: problem) { if state.shown != nil { state.links.again() } else { state.load() } }
                    case .graph(let graph): drawing(graph, area.size.width)
                    }
                }.padding(16).frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    @ViewBuilder private func drawing(_ graph: OKGGraph, _ width: CGFloat) -> some View {
        if let entry = state.shown?.entry {
            if let text = graph.hiddenText {
                VStack(alignment: .leading, spacing: 2) {
                    Text(text)
                    Text("You can reach all of them in the list.").foregroundStyle(Foundry.secondary)
                }.font(.callout).fixedSize(horizontal: false, vertical: true).accessibilityElement(children: .combine)
            }
            OKGGraphDrawing(graph: graph, entry: entry, wide: Self.wide(width, textSize)) { browser.follow($0) }
            if graph.groups.isEmpty, !state.links.hasMore { Text("This entry has no relations.").foregroundStyle(Foundry.secondary) }
            if let problem = state.links.problem { OKGNotice(problem: problem) { state.links.again() } }
            else if state.links.loading { ProgressView("Loading…") }
            else if state.links.hasMore {
                // The Mac sends the outgoing ones first, so the incoming ones can be on a later page.
                VStack(alignment: .leading, spacing: 2) {
                    if graph.incoming.isEmpty { Text("If other entries point to this one, they come after these.").font(.callout) }
                    Button("Load more relations") { state.links.more() }.frame(minHeight: 44)
                    Text("\(state.links.items.count.formatted()) of \(state.links.total.formatted()) are loaded").font(.callout).foregroundStyle(Foundry.secondary)
                }
            }
        }
    }
}

/// Where the parts of the drawing stand.
struct OKGSpots: PreferenceKey {
    static var defaultValue: [OKGSpot: Anchor<CGRect>] { [:] }
    static func reduce(value: inout [OKGSpot: Anchor<CGRect>], nextValue: () -> [OKGSpot: Anchor<CGRect>]) { value.merge(nextValue()) { $1 } }
}

private extension View {
    func spot(_ spot: OKGSpot) -> some View { anchorPreference(key: OKGSpots.self, value: .bounds) { [spot: $0] } }
}

/// The centre, its groups and their entries as real views with lines behind them, so that text grows, wraps and is read aloud.
/// Nothing moves by itself.
struct OKGGraphDrawing: View {
    let graph: OKGGraph
    let entry: OKGEntry
    let wide: Bool
    let follow: (OKGEntry) -> Void

    var body: some View {
        parts.backgroundPreferenceValue(OKGSpots.self) { anchors in
            GeometryReader { area in
                let wires = OKGWire.all(graph, anchors.mapValues { area[$0] }, wide: wide)
                ForEach(wires.indices, id: \.self) { at in
                    wires[at].path.stroke(Foundry.secondary, style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
                    wires[at].arrow.fill(Foundry.accent)
                }
            }.accessibilityHidden(true)
        }
    }

    @ViewBuilder private var parts: some View {
        if wide {
            // With long columns the centre stands at the top, where the reading begins.
            HStack(alignment: graph.drawn > 8 ? .top : .center, spacing: 48) {
                column(graph.incoming, "From other entries", mirrored: true)
                centre.frame(width: 200).accessibilitySortPriority(1)
                column(graph.outgoing, "To other entries")
            }.accessibilityElement(children: .contain)
        } else {
            VStack(alignment: .leading, spacing: 20) {
                centre
                if !graph.outgoing.isEmpty { column(graph.outgoing, "To other entries").padding(.leading, 40) }
                if !graph.incoming.isEmpty { column(graph.incoming, "From other entries").padding(.leading, 40) }
            }
        }
    }

    private var centre: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(entry.title).font(.headline)
            Text(OKGWords.type(entry.type)).font(.callout).foregroundStyle(Foundry.secondary)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(12).frame(maxWidth: .infinity, minHeight: 60, alignment: .leading)
        .background(Foundry.raised, in: .rect(cornerRadius: 12))
        .overlay { RoundedRectangle(cornerRadius: 12).stroke(Foundry.accent, lineWidth: 2) }
        .spot(.centre)
        .accessibilityElement(children: .ignore).accessibilityLabel("Centre: \(entry.title), \(OKGWords.type(entry.type))").accessibilityAddTraits(.isHeader)
    }

    @ViewBuilder private func column(_ groups: [OKGGraph.Group], _ title: String, mirrored: Bool = false) -> some View {
        VStack(alignment: mirrored ? .trailing : .leading, spacing: 16) {
            if !groups.isEmpty { Text(title).font(.callout).foregroundStyle(Foundry.secondary).accessibilityAddTraits(.isHeader) }
            ForEach(groups) { group in
                VStack(alignment: mirrored ? .trailing : .leading, spacing: 8) {
                    // Each entry says its relation itself.
                    Label(OKGWords.name(group.label), systemImage: group.incoming != mirrored ? "arrow.left" : "arrow.right")
                        .font(.callout.weight(.semibold)).fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, 10).padding(.vertical, 6)
                        .background(Foundry.raised, in: .rect(cornerRadius: 10))
                        .spot(.group(group.id)).accessibilityHidden(true)
                    ForEach(group.nodes) { node in OKGGraphNode(link: node.link, follow: follow).spot(.node(node.id)).padding(mirrored ? .trailing : .leading, 24) }
                }
            }
        }.frame(maxWidth: .infinity, alignment: mirrored ? .trailing : .leading)
    }
}

/// One entry at the end of a relation. A link that fits several entries offers them; one that fits none is only text.
private struct OKGGraphNode: View {
    let link: OKGLink
    let follow: (OKGEntry) -> Void

    var body: some View {
        if let entry = link.entry {
            Button { follow(entry) } label: { card(entry.title, OKGWords.type(entry.type)) }
                .buttonStyle(.plain).accessibilityLabel(link.spoken).accessibilityHint("Makes it the centre")
        } else if !link.candidates.isEmpty {
            Menu {
                ForEach(link.candidates.indices, id: \.self) { at in
                    Button(link.candidates[at].title + ", " + OKGWords.type(link.candidates[at].type)) { follow(link.candidates[at]) }
                }
                let left = link.candidates_total - link.candidates.count
                if left > 0 { Text("\(left) more are not listed. Search for the name.") }
            } label: { card(link.link, link.missing ?? "", missing: true) }
                .buttonStyle(.plain).accessibilityLabel(link.spoken).accessibilityHint("Shows them")
        } else {
            card(link.link, link.missing ?? "", missing: true).accessibilityElement(children: .ignore).accessibilityLabel(link.spoken)
        }
    }

    private func card(_ title: String, _ detail: String, missing: Bool = false) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).foregroundStyle(Foundry.text)
            Text(detail).font(.callout).foregroundStyle(Foundry.secondary)
        }
        .multilineTextAlignment(.leading).fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 12).padding(.vertical, 8)
        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
        .background(Foundry.card, in: .rect(cornerRadius: 10))
        .overlay { RoundedRectangle(cornerRadius: 10).stroke(Foundry.secondary, style: StrokeStyle(lineWidth: 1, dash: missing ? [5, 4] : [])) }
        .contentShape(Rectangle())
    }
}
