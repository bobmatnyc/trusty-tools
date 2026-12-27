import SwiftUI

/// The OKG Explorer: browse, search and follow an assistant's knowledge, read only (#14391).
///
/// Why: the owner reads the knowledge on the iPad; the tree itself stays on the Mac.
/// What: a wide place shows the list and the entry side by side, a narrow one shows one of them. Both show the same way
/// (`OKGBrowser.steps`), so a change of the width keeps it.
/// It draws nothing after the lock, and nothing while the app is not active, so that the app switcher has no picture of it.
/// Test: `PhoneOKGTests`, `PhoneOKGLockTests`; pictures from `PhoneOKGPictureTests`. VoiceOver needs a hand check.
struct OKGExplorer: View {
    /// The ones the app knows; those without the routes are not offered.
    let assistants: [String]
    let back: () -> Void
    let close: () -> Void
    @State private var browser: OKGBrowser
    @State private var inactive = false
    @State private var allowed = OKGAllowed()
    @State private var checks = 0
    @Environment(\.dynamicTypeSize) private var textSize

    init(assistants: [String], browser: OKGBrowser, back: @escaping () -> Void, close: @escaping () -> Void) {
        (self.assistants, self.back, self.close) = (assistants, back, close)
        _browser = State(initialValue: browser)
    }

    static func sideBySide(_ width: CGFloat, _ size: DynamicTypeSize) -> Bool { width >= 600 && !size.isAccessibilitySize }

    var body: some View {
        ZStack {
            Foundry.canvas.ignoresSafeArea()
            // Taken away, not popped: a page that slides out would still show its title.
            if !browser.ended { columns.task(id: checks) { await allowed.check(browser.api, assistants) }.opacity(inactive ? 0 : 1).accessibilityHidden(inactive) }
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.willResignActiveNotification)) { _ in inactive = true }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.didBecomeActiveNotification)) { _ in inactive = false }
        .onAppear { browser.start() }
        .onDisappear { browser.clear() }
    }

    private var columns: some View {
        @Bindable var browser = browser
        return GeometryReader { area in
            if Self.sideBySide(area.size.width, textSize) {
                HStack(spacing: 0) {
                    NavigationStack(path: $browser.listSteps) { home(done: nil) }
                        .frame(width: min(380, area.size.width * 0.42))
                    Rectangle().fill(Foundry.border).frame(width: 1).ignoresSafeArea().accessibilityHidden(true)
                    entries(path: $browser.laterEntries)
                }
            } else {
                NavigationStack(path: $browser.steps) { home(done: close) }
            }
        }
    }

    private func home(done: (() -> Void)?) -> some View {
        OKGHome(browser: browser, assistants: allowed.names, notice: allowed.notice(browser.assistant, of: assistants), choose: choose) { checks += 1 }
            .modifier(OKGSurface(title: "OKG Explorer", done: done))
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Settings", action: back) } }
            .navigationDestination(for: OKGStep.self) { page($0, done: done) }
    }

    @ViewBuilder private func entries(path: Binding<[OKGStep]>) -> some View {
        if let first = browser.firstEntry {
            NavigationStack(path: path) {
                page(first, done: close).navigationDestination(for: OKGStep.self) { page($0, done: close) }
            }.id(first)
        } else {
            NavigationStack {
                ContentUnavailableView("Choose an entry", systemImage: "book.closed", description: Text("Its properties, text, sources and relations appear here."))
                    .modifier(OKGSurface(title: "", done: close))
            }
        }
    }

    @ViewBuilder private func page(_ step: OKGStep, done: (() -> Void)?) -> some View {
        switch step {
        case .type(let state): OKGTypePage(browser: browser, state: state).modifier(OKGSurface(title: browser.refusal.problem == nil ? OKGTypePage.title(state.type) : "Entries", done: done))
        case .entry(let state): OKGEntryPage(browser: browser, state: state).modifier(OKGSurface(title: OKGEntryPage.title(browser, state), done: done))
        }
    }

    private func choose(_ assistant: String) {
        if assistant != browser.assistant { browser = browser.change(to: assistant) }
    }
}

private struct OKGSurface: ViewModifier {
    let title: String
    let done: (() -> Void)?

    func body(content: Content) -> some View {
        content.modifier(SettingsSurface()).navigationTitle(title).toolbar {
            if let done { ToolbarItem(placement: .confirmationAction) { Button("Done", action: done) } }
        }
    }
}

/// The search field over the types, the entries that fit while typing, or the results.
private struct OKGHome: View {
    @Bindable var browser: OKGBrowser
    /// Only those the Mac allows.
    let assistants: [String]
    let notice: OKGAllowed.Notice?
    let choose: (String) -> Void
    let check: () -> Void
    @FocusState private var typing: Bool

    var body: some View {
        VStack(spacing: 0) {
            if ChatAPI.offersOKG(browser.assistant) { field }
            List {
                if !ChatAPI.offersOKG(browser.assistant) {
                    said
                    picker
                } else if browser.results.asked {
                    OKGUnlessRefused(browser: browser, list: browser.results) {
                        Section("Results") {
                            OKGRows(list: browser.results, waiting: "Searching…", empty: "Nothing was found. Try other words.") { hit in
                                OKGEntryRow(browser: browser, entry: hit.entry, passage: hit.passage)
                            }
                        }
                    }
                } else if browser.suggestions.asked {
                    Section {
                        Button("Search everything for “\(browser.words ?? "")”", systemImage: "text.magnifyingglass", action: search)
                    }
                    OKGUnlessRefused(browser: browser, list: browser.suggestions) {
                        Section("Titles") {
                            OKGRows(list: browser.suggestions, waiting: "Looking for titles…", empty: "No title starts like this.") { entry in
                                OKGEntryRow(browser: browser, entry: entry)
                            }
                        }
                    }
                } else {
                    // The types say the same with their own "Try again".
                    if browser.types.problem == nil, browser.refusal.problem == nil { said }
                    picker
                    OKGUnlessRefused(browser: browser, list: browser.types, asked: check) { types }
                }
            }.scrollDismissesKeyboard(.immediately)
        }
    }

    @ViewBuilder private var said: some View {
        switch notice {
        case .checking: ProgressView("Asking your Mac…")
        case .chooseAnother: Section { OKGNotice(title: "Not available for \(browser.assistant)", detail: "Choose another assistant.") }
        case .problem(let problem): Section { OKGNotice(problem: problem, again: check) }
        case nil: EmptyView()
        }
    }

    private var field: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").foregroundStyle(Foundry.secondary).accessibilityHidden(true)
            TextField("Search", text: $browser.query, prompt: Text("Name or word").foregroundStyle(Foundry.secondary))
                .focused($typing).submitLabel(.search).onSubmit(search)
                .autocorrectionDisabled().textInputAutocapitalization(.never)
                .accessibilityIdentifier("okg.search")
            if !browser.query.isEmpty {
                Button { browser.query = "" } label: {
                    Image(systemName: "xmark.circle.fill").frame(width: 44, height: 44).contentShape(Rectangle())
                }.accessibilityLabel("Clear search")
            }
        }
        .frame(minHeight: 44).padding(.leading, 12)
        .background(Foundry.raised, in: .rect(cornerRadius: 10)).padding(.horizontal, 16).padding(.vertical, 8)
    }

    private func search() {
        typing = false
        browser.search()
    }

    @ViewBuilder private var picker: some View {
        if assistants.contains(where: { $0 != browser.assistant }) {
            Section {
                Picker("Assistant", selection: Binding(get: { browser.assistant }, set: { choose($0) })) {
                    // A choice must be in its list, also one that is not offered.
                    ForEach(assistants.contains(browser.assistant) ? assistants : [browser.assistant] + assistants, id: \.self) { Text($0) }
                }
            }
        }
    }

    @ViewBuilder private var types: some View {
        let list = browser.types, found = OKGBrowser.ordered(list.items)
        Section {
            if !found.isEmpty {
                if !found.contains(where: { OKGWords.isPeople($0.type) }), !list.hasMore {
                    LabeledContent { Text("None yet") } label: { Label("People", systemImage: "person.2") }
                }
                ForEach(found, id: \.type) { one in
                    typeRow(OKGTypePage.title(one.type), symbol: OKGWords.isPeople(one.type) ? "person.2" : "tag", count: one.count, type: one.type)
                }
                if !list.hasMore {
                    typeRow("All entries", symbol: "list.bullet", count: found.reduce(0) { $0 + $1.count }, type: nil)
                }
            }
            OKGListEnd(list: list, asked: check, waiting: "Loading types…", empty: "\(browser.assistant) has no knowledge yet.")
        } header: { Text("Browse") } footer: {
            if list.skipped > 0 { Text(list.skipped == 1 ? "1 file can’t be shown." : "\(list.skipped) files can’t be shown.") }
        }
    }

    private func typeRow(_ name: String, symbol: String, count: Int, type: String?) -> some View {
        Button { browser.open(type: type) } label: {
            HStack {
                Label(name, systemImage: symbol)
                Spacer()
                Text(count.formatted()).foregroundStyle(Foundry.secondary)
                OKGChevron()
            }.contentShape(Rectangle())
        }.buttonStyle(.plain)
    }
}

private struct OKGTypePage: View {
    let browser: OKGBrowser
    let state: OKGTypeState

    static func title(_ type: String?) -> String {
        guard let type else { return "All entries" }
        return OKGWords.isPeople(type) ? "People" : OKGWords.type(type)
    }

    var body: some View {
        List {
            OKGUnlessRefused(browser: browser, list: state.list) {
                Section {
                    OKGRows(list: state.list, waiting: "Loading entries…", empty: "There are no entries here.") { entry in
                        OKGEntryRow(browser: browser, entry: entry)
                    }
                }
            }
        }
    }
}

/// #14439: the rows of a list, or only the refusal; see `OKGBrowser.instead`.
private struct OKGUnlessRefused<Item: Decodable & Sendable, Rows: View>: View {
    let browser: OKGBrowser
    let list: OKGList<Item>
    var asked: () -> Void = {}
    @ViewBuilder let rows: () -> Rows

    var body: some View {
        switch browser.instead(of: list) {
        case nil: rows()
        case .loading: ProgressView("Asking your Mac…")
        case .refused(let problem): OKGNotice(problem: problem) { list.again(); asked() }
        }
    }
}

/// Rows over the items as they were when the list was drawn. SwiftUI can ask for an old row once more after the list got
/// shorter; an index into the list itself then ends the app.
/// Test: `PhoneOKGLockTests.testAListMayEmptyUnderItsRows`.
struct OKGItems<Item, Row: View>: View {
    let items: [Item]
    @ViewBuilder let row: (Item) -> Row

    var body: some View { ForEach(items.indices, id: \.self) { row(items[$0]) } }
}

/// The entries of a list, then what the list says at its end.
private struct OKGRows<Item: Decodable & Sendable, Row: View>: View {
    let list: OKGList<Item>
    let waiting: String
    let empty: String
    @ViewBuilder let row: (Item) -> Row

    var body: some View {
        if list.restarted { Text("The knowledge changed. The list begins anew.").foregroundStyle(Foundry.secondary) }
        OKGItems(items: list.items, row: row)
        OKGListEnd(list: list, waiting: waiting, empty: empty)
    }
}

/// The state of a list in words: loading, a problem, empty, or that there is more.
struct OKGListEnd<Item: Decodable & Sendable>: View {
    let list: OKGList<Item>
    var asked: () -> Void = {}
    let waiting: String
    let empty: String

    var body: some View {
        switch list.state {
        case .problem(let problem): OKGNotice(problem: problem) { list.again(); asked() }
        case .loading: ProgressView(list.items.isEmpty ? waiting : "Loading…")
        case .empty: Text(empty).foregroundStyle(Foundry.secondary)
        case .waiting, .complete: EmptyView()
        case .more:
            Button { list.more() } label: {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Show more")
                    Text("\(list.items.count) of \(list.total) are shown").font(.callout).foregroundStyle(Foundry.secondary)
                }.frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
            }
        }
    }
}

/// One plain sentence for what happened, one for what to do.
struct OKGNotice: View {
    let title: String
    let detail: String
    var again: (() -> Void)?

    init(title: String, detail: String) { (self.title, self.detail) = (title, detail) }

    init(problem: OKGProblem, again: @escaping () -> Void) {
        title = problem.title(device: UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone")
        detail = problem.detail
        self.again = again
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title).font(.headline).accessibilityAddTraits(.isHeader)
            Text(detail)
        }.fixedSize(horizontal: false, vertical: true).padding(.vertical, 4)
        if let again { Button("Try again", action: again) }
    }
}

private struct OKGChevron: View {
    var body: some View {
        Image(systemName: "chevron.forward").font(.footnote.weight(.semibold)).foregroundStyle(Foundry.secondary).accessibilityHidden(true)
    }
}

/// An entry of a list. Tapping it begins the way at the right, or opens its page in a narrow place.
private struct OKGEntryRow: View {
    let browser: OKGBrowser
    let entry: OKGEntry
    var passage: OKGPassage?

    private var open: Bool {
        if case .entry(let state) = browser.firstEntry { state.id == entry.id } else { false }
    }

    var body: some View {
        Button { browser.open(entry) } label: { OKGEntryLabel(entry: entry, passage: passage) }
            .buttonStyle(.plain).accessibilityAddTraits(open ? .isSelected : [])
            .listRowBackground(open ? Foundry.raised : nil)
    }
}

/// Title, type and a passage; the whole row takes the tap.
struct OKGEntryLabel: View {
    let entry: OKGEntry
    var passage: OKGPassage?

    var body: some View {
        HStack {
            VStack(alignment: .leading, spacing: 3) {
                Text(entry.title)
                Text(OKGWords.type(entry.type)).font(.callout).foregroundStyle(Foundry.secondary)
                if let passage {
                    Text("\(passage.before)\(Text(passage.hit).bold().foregroundStyle(Foundry.text))\(passage.after)")
                        .font(.callout).foregroundStyle(Foundry.secondary).lineLimit(4)
                }
            }
            Spacer(minLength: 8)
            OKGChevron()
        }.frame(minHeight: 44).contentShape(Rectangle())
    }
}
