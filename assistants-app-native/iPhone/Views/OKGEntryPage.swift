import SwiftUI

/// The text of an entry can come from a message, so its links open only the web and a new mail.
/// Test: `PhoneOKGTests`.
enum OKGLinks {
    static func opens(_ url: URL) -> Bool { ["https", "http", "mailto"].contains(url.scheme?.lowercased() ?? "") }

    static var action: OpenURLAction { OpenURLAction { opens($0) ? .systemAction : .discarded } }
}

/// One entry with its properties, relations, text and sources (#14391). A related entry opens one step deeper.
/// Test: `PhoneOKGTests`; pictures from `PhoneOKGPictureTests`.
struct OKGEntryPage: View {
    let browser: OKGBrowser
    let state: OKGEntryState

    enum Showing: Equatable { case loading, refused(OKGProblem), graph, list }

    /// #14439: after a refusal neither view shows what was read before, also on the way back. A failed connection is no refusal.
    /// Test: `PhoneOKGGraphTests.testARefusedReadLeavesNothingOfAnEntry`.
    static func showing(_ browser: OKGBrowser, _ state: OKGEntryState) -> Showing {
        if let problem = browser.refusal.problem { return state.loading ? .loading : .refused(problem) }
        return browser.graph ? .graph : .list
    }

    /// The title is the name of the entry, so it goes too.
    static func title(_ browser: OKGBrowser, _ state: OKGEntryState) -> String { browser.refusal.problem == nil ? state.title : "Entry" }

    var body: some View {
        switch Self.showing(browser, state) {
        case .loading: List { ProgressView("Loading entry…") }
        case .refused(let problem): List { OKGNotice(problem: problem) { state.load() } }
        case .graph: OKGGraphPage(browser: browser, state: state)
        case .list: list
        }
    }

    private var list: some View {
        List {
            if let shown = state.shown {
                Section {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(shown.entry.title).font(.title2.bold()).textSelection(.enabled).accessibilityAddTraits(.isHeader)
                        Text(OKGWords.type(shown.entry.type)).foregroundStyle(Foundry.secondary)
                    }.fixedSize(horizontal: false, vertical: true)
                    if shown.links.total > 0 {
                        Button("Show its relations as a graph", systemImage: "point.3.connected.trianglepath.dotted") { browser.graph = true }
                    }
                }
                properties(shown)
                Section("Relations") {
                    OKGItems(items: state.links.items) { OKGLinkRow(browser: browser, link: $0) }
                    OKGListEnd(list: state.links, waiting: "Loading relations…", empty: "This entry has no relations.")
                }
                text
                sources(shown.entry)
            } else if let problem = state.problem {
                OKGNotice(problem: problem) { state.again() }
            } else {
                ProgressView("Loading entry…")
            }
        }
    }

    @ViewBuilder private func properties(_ shown: OKGShown) -> some View {
        let left = shown.properties_total - shown.properties.count
        if shown.properties_total > 0 {
            Section {
                ForEach(shown.properties.indices, id: \.self) { index in
                    let one = shown.properties[index]
                    VStack(alignment: .leading, spacing: 2) {
                        Text(OKGWords.name(one.name)).font(.callout).foregroundStyle(Foundry.secondary)
                        Text(one.value.plain).textSelection(.enabled)
                        if one.cut { Text("Only the beginning is shown.").font(.callout).foregroundStyle(Foundry.secondary) }
                    }.fixedSize(horizontal: false, vertical: true).accessibilityElement(children: .combine)
                }
            } header: { Text("Properties") } footer: {
                if left > 0 { Text(left == 1 ? "1 property is only on your Mac." : "\(left) properties are only on your Mac.") }
            }
        }
    }

    private var text: some View {
        Section("Text") {
            if state.text.isEmpty { Text("This entry has no text.").foregroundStyle(Foundry.secondary) }
            else { ReplyTextView(text: OKGWords.withoutBrackets(state.text), streaming: false).environment(\.openURL, OKGLinks.action) }
            if let problem = state.problem { OKGNotice(problem: problem) { state.again() } }
            else if state.loading { ProgressView("Loading…") }
            else if state.hasMoreText { Button("Show more of the text") { state.moreText() } }
        }
    }

    private func sources(_ entry: OKGEntry) -> some View {
        Section {
            ForEach(entry.sources.indices, id: \.self) { OKGSourceRow(source: entry.sources[$0]) }
            if entry.sources_total == 0 { Text("No source is named.").foregroundStyle(Foundry.secondary) }
        } header: { Text("Sources") } footer: {
            let left = entry.sources_total - entry.sources.count
            if left > 0 { Text(left == 1 ? "1 source is only on your Mac." : "\(left) sources are only on your Mac.") }
        }
    }
}

/// A source has no title: its address stays on the Mac.
struct OKGSourceRow: View {
    let source: OKGSource

    /// Free text; only a real time is written in the reader's way.
    static func time(_ text: String) -> String {
        guard let date = try? Date(text, strategy: .iso8601) else { return text }
        return date.formatted(date: .abbreviated, time: .shortened)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(source.kind.map(OKGWords.name) ?? "Unknown kind")
            ForEach([source.source_id, source.timestamp.map(Self.time), source.trust.map { "Trust: " + $0 }].compactMap(\.self), id: \.self) {
                Text($0).font(.callout).foregroundStyle(Foundry.secondary)
            }
        }.fixedSize(horizontal: false, vertical: true).accessibilityElement(children: .combine)
    }
}

/// One relation. A link that fits several entries lists them; one that fits none is only text.
private struct OKGLinkRow: View {
    let browser: OKGBrowser
    let link: OKGLink

    var body: some View {
        if let entry = link.entry {
            Button { browser.follow(entry) } label: {
                VStack(alignment: .leading, spacing: 3) {
                    kind
                    OKGEntryLabel(entry: entry)
                }
            }.buttonStyle(.plain)
        } else {
            VStack(alignment: .leading, spacing: 3) {
                kind
                Text(link.link)
                Text((link.missing ?? "") + (link.candidates_total > 0 ? ":" : ""))
                    .font(.callout).foregroundStyle(Foundry.secondary)
            }.fixedSize(horizontal: false, vertical: true).accessibilityElement(children: .combine)
            ForEach(link.candidates.indices, id: \.self) { index in
                Button { browser.follow(link.candidates[index]) } label: { OKGEntryLabel(entry: link.candidates[index]) }
                    .buttonStyle(.plain).padding(.leading, 16)
            }
            if link.candidates_total > link.candidates.count {
                Text("\(link.candidates_total - link.candidates.count) more are not listed. Search for the name.")
                    .font(.callout).foregroundStyle(Foundry.secondary).padding(.leading, 16)
            }
        }
    }

    private var kind: some View {
        Label(link.incoming ? link.name + ", from the other entry" : link.name, systemImage: link.incoming ? "arrow.left" : "arrow.right")
            .font(.callout).foregroundStyle(Foundry.secondary)
    }
}
