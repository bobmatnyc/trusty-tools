import SwiftUI

/// Only display event metadata, never a prompt, tool argument, result or model narration.
extension TurnStep {
    /// #14098: `raw` without an `mcp__<server>__` prefix, so an MCP tool gets its own label.
    static func bareToolName(_ raw: String?) -> String? {
        guard let raw, raw.hasPrefix("mcp__") else { return raw }
        let rest = raw.dropFirst(5)
        guard let split = rest.range(of: "__") else { return raw }
        return String(rest[split.upperBound...])
    }

    /// The step table's row for this step; `nil` for a saved step that is text (#14098).
    var row: StepRow? { StepTable.row(kind: kind, name: name) }

    var activityDetail: String? {
        guard let row else { return nil }
        let end = failed == true || state == "failed" ? " failed" : [nil, "done"].contains(state) ? "" : " ended"
        return row.label + end + (ms.map { " · " + Self.duration($0) } ?? "")
    }

    static func duration(_ milliseconds: Int) -> String {
        let s = max(0, milliseconds) / 1000
        if s == 0 { return "<1s" }
        return s < 60 ? "\(s)s" : "\(s / 60)m \(s % 60)s"
    }
}

/// One step of the running turn, as the live row shows it (#14098).
struct LiveStep: Equatable, Identifiable {
    /// `ended`: the turn stopped or the stream was lost, so the step's own result is not known.
    enum State: String { case running, done, failed, ended }
    let id: Int
    let kind: String
    let name: String?
    let row: StepRow
    /// The step's own start, so the row's clock runs only while a real step does.
    let start: ContinuousClock.Instant
    var state: State
    var agent: String?
    var ms: Int?

    var accessibilityLabel: String {
        switch state {
        case .failed: row.label + " failed"
        default: row.label + ", " + state.rawValue
        }
    }
}

/// Why: the owner wants to see what happens behind the scenes after a send (#14098).
/// What: turns stream events into the steps of one turn, in arrival order. Only an event
/// adds or ends a step; the first reply text and the end of the turn settle what is open.
/// Test: `TurnActivityTests`.
struct TurnActivity {
    var status = "Sending"
    /// Every step so far, the newest last.
    private(set) var live: [LiveStep] = []
    /// The steps that are over, in start order, kept with the reply.
    var steps: [TurnStep] {
        live.filter { $0.state != .running }.map {
            TurnStep(kind: $0.kind, name: $0.name, agent: $0.agent, ms: $0.ms,
                     failed: $0.state == .failed ? true : nil, state: $0.state == .ended ? "ended" : nil)
        }
    }
    /// Reply text is arriving and no newer step has started.
    private(set) var answering = false

    mutating func receive(_ kind: String, _ event: ChatAPI.Event, at now: ContinuousClock.Instant = .now) {
        switch kind {
        case "connected": status = "Waiting for a reply"
        case "progress":
            switch event.state {
            case "dispatched": status = "With the assistant"
            case "reply_received": status = "Preparing the reply"
            case "saved": status = "Reply saved"
            default: return
            }
        case "chunk":
            if event.text?.isEmpty == false {
                status = StepTable.row("reply").label
                answering = true
                settle(.done)
            }
        case "failure", "done": end()
        default:
            guard let row = StepTable.row(kind: kind, name: event.name) else { return }
            if event.state == "running" {
                status = row.label
                answering = false
                live.append(LiveStep(id: live.count, kind: kind, name: event.name, row: row, start: now, state: .running, agent: event.agent))
            } else if let state = LiveStep.State(rawValue: event.state ?? (kind == "delegation" || kind == "handoff" ? "done" : "")) {
                status = state == .failed ? row.label + " failed" : "Waiting for a reply"
                if let i = live.firstIndex(where: { $0.state == .running && $0.kind == kind && (event.name == nil || $0.name == event.name) }) {
                    live[i].state = state
                    live[i].ms = event.ms
                } else {
                    answering = false
                    live.append(LiveStep(id: live.count, kind: kind, name: event.name, row: row, start: now, state: state, agent: event.agent, ms: event.ms))
                }
            }
        }
    }

    /// The turn is over: a step still open has no known result.
    mutating func end() { settle(.ended) }

    private mutating func settle(_ state: LiveStep.State) {
        for i in live.indices where live[i].state == .running { live[i].state = state }
    }
}

/// What the one line shows: earlier steps as icons, then the newest step or the turn's own state.
///
/// Test: `StepLineTests`.
struct StepLine: Equatable {
    var earlier: [LiveStep] = []
    var icon: StepRow
    var label: String
    /// The newest step; `nil` when the line ends in a state of the turn.
    var step: LiveStep?

    /// `status` is the store's words for the turn before any step event.
    init(_ activity: TurnActivity, status: String, stopping: Bool) {
        let live = activity.live
        if stopping || activity.answering {
            earlier = live
            icon = StepTable.row(stopping ? "stop" : "reply")
            label = icon.label
        } else if let newest = live.last {
            earlier = live.dropLast()
            step = newest
            icon = newest.row
            label = newest.row.label + (newest.state == .failed ? " failed" : "")
        } else {
            icon = StepTable.row("wait")
            label = status
        }
    }

    /// The newest part's VoiceOver label; `uncounted` is how many earlier steps the row draws neither as icons nor as "+N".
    func spoken(uncounted: Int = 0) -> String {
        (step?.accessibilityLabel ?? label) + (uncounted > 0 ? ", " + Self.earlier(uncounted) : "")
    }

    static func earlier(_ count: Int) -> String { "\(count) earlier \(count == 1 ? "step" : "steps")" }
}

/// A step's SF Symbol: one weight and one rendering mode for every step.
struct StepIcon: View {
    let row: StepRow
    var running = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Image(systemName: row.symbol)
            .symbolRenderingMode(.monochrome).fontWeight(.medium).imageScale(.medium)
            .symbolEffect(.pulse, options: .repeating, isActive: running && !reduceMotion)
    }
}

/// One line that keeps the newest step's words: earlier icons that do not fit become a count,
/// then the clock goes, then the count, and last the words get smaller.
struct StepLineView: View {
    let line: StepLine

    var body: some View {
        let count = line.earlier.count
        ViewThatFits(in: .horizontal) {
            ForEach([count] + [16, 12, 9, 7, 5, 3, 2, 1, 0].filter { $0 < count }, id: \.self) { row(showing: $0) }
            row(showing: 0, clock: false)
            row(showing: 0, clock: false, counted: false)
        }
        .frame(maxWidth: .infinity, minHeight: 28, alignment: .leading)
        .font(.subheadline).foregroundStyle(Foundry.secondary)
        .accessibilityElement(children: .contain).accessibilityLabel("Assistant steps")
    }

    private func row(showing shown: Int, clock: Bool = true, counted: Bool = true) -> some View {
        let hidden = line.earlier.count - shown
        return HStack(spacing: 10) {
            if hidden > 0, counted {
                Text("+\(hidden)").monospacedDigit().fixedSize()
                    .accessibilityLabel(StepLine.earlier(hidden))
            }
            ForEach(line.earlier.suffix(shown)) { step in
                HStack(spacing: 2) {
                    StepIcon(row: step.row, running: step.state == .running)
                    if step.state == .failed { Image(systemName: "xmark").imageScale(.small).fontWeight(.medium) }
                }
                .accessibilityElement(children: .ignore).accessibilityLabel(step.accessibilityLabel)
                .help(step.accessibilityLabel)
            }
            HStack(spacing: 6) {
                StepIcon(row: line.icon, running: line.step.map { $0.state == .running } ?? true)
                if line.step?.state == .failed { Image(systemName: "xmark").imageScale(.small).fontWeight(.medium) }
                Text(line.label).fontWeight(.medium).lineLimit(1).minimumScaleFactor(0.5)
            }
            .foregroundStyle(Foundry.text)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(line.spoken(uncounted: counted ? 0 : hidden))
            if clock, let step = line.step, step.state == .running {
                TimelineView(.periodic(from: .now, by: 1)) { _ in
                    let s = Int(step.start.duration(to: .now).components.seconds)
                    Text(String(format: "%d:%02d", s / 60, s % 60)).monospacedDigit().fixedSize()
                }.accessibilityHidden(true)
            }
        }
    }
}

/// The transcript's live row for the turn in progress (#14098).
///
/// Why: the status was only in a tooltip, so the transcript showed nothing before the answer.
/// What: shown from the server's receipt, which puts the prompt in the transcript, to the end of
/// the turn. Before it the last message is an older one, so the composer alone shows the send. After the turn, `ReplyWork` takes its place on the reply.
/// Test: `StepLineTests`, `StepRowSnapshotTests`.
struct LiveActivityRow: View {
    let store: ChatStore
    let key: ThreadKey

    /// Under the last message once that is the turn's own prompt, until a streaming reply carries the row above its text.
    static func atEnd(_ messages: [Message], store: ChatStore, key: ThreadKey) -> Bool {
        store.turnActivity[key] != nil && !(messages.last.map { store.isStreaming($0, in: key) } ?? false)
    }

    var body: some View {
        if let activity = store.turnActivity[key] {
            StepLineView(line: StepLine(activity, status: store.activity[key] ?? activity.status,
                                        stopping: store.stopping.contains(key)))
        }
    }
}

/// A finished reply's steps: one line that opens into the list.
struct ReplyWork: View {
    let message: Message
    @State var expanded = false

    var body: some View {
        let steps = message.steps.filter { $0.row != nil }
        if !steps.isEmpty {
            let elapsed = message.workedMS.map { "Worked for " + TurnStep.duration($0) }
            let count = String(steps.count) + (steps.count == 1 ? " step" : " steps")
            VStack(alignment: .leading, spacing: 0) {
                Button { expanded.toggle() } label: {
                    HStack(spacing: 8) {
                        Text([elapsed, count].compactMap { $0 }.joined(separator: " · "))
                            .font(.subheadline.weight(.medium)).fixedSize(horizontal: false, vertical: true)
                        Image(systemName: expanded ? "chevron.down" : "chevron.right").font(.caption2.bold())
                    }.frame(minHeight: 44).contentShape(Rectangle())
                }.buttonStyle(.plain).accessibilityValue(expanded ? "Expanded" : "Collapsed")
                if expanded {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(steps.indices, id: \.self) { i in
                            if let row = steps[i].row {
                                Label { Text(steps[i].activityDetail ?? row.label) } icon: { StepIcon(row: row) }
                            }
                        }
                    }.padding(.vertical, 3)
                }
            }.font(.footnote).foregroundStyle(Foundry.secondary)
        }
    }
}
