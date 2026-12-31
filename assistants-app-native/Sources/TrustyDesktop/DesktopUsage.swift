#if os(macOS)
import SwiftUI

struct UsageReport: Decodable {
    let assistants: [String: String]
    let rows: [Row]
    let zone: String
    let excluded: Int
    let missing: [String]
    // See #12453: lost meter writes; optional so the older shape still decodes.
    let unmetered: Int?

    /// The usage.html notice for lost meter writes, or nil when none were lost.
    var unmeteredNotice: String? {
        guard let count = unmetered, count > 0 else { return nil }
        return "\(count.formatted()) \(count == 1 ? "request was" : "requests were") not recorded, so costs are incomplete."
    }

    struct Row: Decodable {
        let day, assistant, thread, title: String
        let requests, tokens, nanos, unpriced: Int
    }

    enum Period: String, CaseIterable {
        case day = "Day", week = "Week", month = "Month"

        func key(_ day: String) -> String {
            switch self {
            case .day: return day
            case .month: return String(day.prefix(7))
            case .week:
                var calendar = Calendar(identifier: .iso8601)
                calendar.timeZone = .gmt
                let format = Date.ISO8601FormatStyle().year().month().day()
                guard let date = try? format.parse(day),
                      let week = calendar.dateInterval(of: .weekOfYear, for: date) else { return day }
                return week.start.formatted(format)
            }
        }
    }

    static func amounts(_ rows: [Row]) -> String {
        let calls = rows.reduce(0) { $0 + $1.requests }
        let tokens = rows.reduce(0) { $0 + $1.tokens }
        let missing = rows.reduce(0) { $0 + $1.unpriced }
        let total = Double(rows.reduce(0) { $0 + $1.nanos }) / 1_000_000_000
        let price = total.formatted(.currency(code: "USD").precision(.fractionLength(2...6)))
        let value = calls == missing ? "—" : price
        return "\(calls) calls · \(tokens.formatted()) tokens · \(value)" + (missing > 0 ? " (\(missing) unpriced)" : "")
    }
}

struct DesktopUsage: View {
    let api: ChatAPI
    @Environment(\.dismiss) private var dismiss
    @State private var report: UsageReport?
    @State private var error: String?
    @State private var period = UsageReport.Period.day
    @State private var agent = ""
    @State private var date = ""
    @State private var refresh = 0
    @State private var loading = false

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("Usage costs").font(.system(.largeTitle, design: .serif).bold())
                Spacer()
                Button { refresh += 1 } label: { Image(systemName: "arrow.clockwise") }
                    .help("Refresh usage").disabled(loading)
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if let error { Text(error).foregroundStyle(.red) }
            if let report {
                results(report)
                // See #12453: totals are low when meter writes were lost.
                if let notice = report.unmeteredNotice { Text(notice).foregroundStyle(.orange) }
                Text("Estimated USD · \(report.zone) · Weeks start Monday. Only recorded model calls are included.\(report.excluded == 0 ? "" : " \(report.excluded) invalid records excluded.")")
                    .font(.caption).foregroundStyle(Foundry.secondary)
            } else if loading { ProgressView() }
            Spacer(minLength: 0)
        }
        .padding(24).frame(minWidth: 740, minHeight: 510)
        .background(Foundry.canvas).foregroundStyle(Foundry.text).tint(Foundry.accent)
        .task(id: refresh) {
            loading = true
            defer { loading = false }
            do { report = try await api.usage(); error = nil }
            catch { self.error = "Couldn’t load usage. Try refreshing." }
        }
    }

    @ViewBuilder private func results(_ report: UsageReport) -> some View {
        let rows = report.rows.filter { agent.isEmpty || $0.assistant == agent }
        let groups = Dictionary(grouping: rows) { period.key($0.day) }
        let dates = groups.keys.sorted(by: >)
        HStack {
            Picker("Group by", selection: $period) {
                ForEach(UsageReport.Period.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }.pickerStyle(.segmented).frame(width: 215)
            Picker("Assistant", selection: $agent) {
                Text("All assistants").tag("")
                ForEach(report.assistants.keys.sorted(), id: \.self) { Text(report.assistants[$0] ?? AssistantName.display($0)).tag($0) } // #14907
            }
            Picker("Period", selection: $date) {
                Text("All dates").tag("")
                ForEach(dates, id: \.self) { Text($0).tag($0) }
            }
        }.labelsHidden().onChange(of: period) { date = "" }.onChange(of: agent) { date = "" }
        if rows.isEmpty {
            ContentUnavailableView("No metered requests yet", systemImage: "chart.bar",
                description: Text("Earlier conversations without token counts can’t be priced."))
        } else {
            Text(UsageReport.amounts(date.isEmpty ? rows : groups[date] ?? [])).font(.headline).monospacedDigit()
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    ForEach(dates.filter { date.isEmpty || $0 == date }, id: \.self) { stamp in
                        let part = groups[stamp] ?? []
                        let agents = Dictionary(grouping: part, by: \.assistant)
                        summary((period == .week ? "Week of " : "") + stamp, part).font(.headline)
                        ForEach(agents.keys.sorted(), id: \.self) { id in
                            let entries = agents[id] ?? []
                            let threads = Dictionary(grouping: entries, by: \.thread)
                            VStack(alignment: .leading, spacing: 10) {
                                summary(report.assistants[id] ?? AssistantName.display(id), entries) // #14907
                                    .bold().foregroundStyle(Foundry.accent)
                                ForEach(threads.keys.sorted(), id: \.self) { key in
                                    let calls = threads[key] ?? []
                                    summary(calls.first?.title ?? key, calls)
                                }
                            }.padding(14).background(Foundry.card, in: RoundedRectangle(cornerRadius: 12))
                        }
                    }
                }
            }
        }
    }

    private func summary(_ title: String, _ rows: [UsageReport.Row]) -> some View {
        HStack {
            Text(title).lineLimit(2).help(title)
            Spacer()
            Text(UsageReport.amounts(rows)).monospacedDigit().fixedSize()
        }
    }
}
#endif
