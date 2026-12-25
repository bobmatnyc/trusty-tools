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

    var activityTitle: String? {
        switch kind {
        case "inference": return "Model call"
        case "tool":
            switch Self.bareToolName(name)?.lowercased() {
            case "gmail", "gmail_read", "gmail_search", "gmail_list_messages",
                 "search_gmail_messages", "get_gmail_message_content": return "Gmail"
            case "slack", "slack_read_thread", "slack_read_channel", "slack_search", "slack_search_messages": return "Slack"
            case "calendar", "calendar_list_events", "get_events", "list_events": return "Calendar"
            case "memory_recall", "memory_list": return "Memory lookup"
            case "web_search": return "Web search"
            case "document_read": return "Document reader"
            case "get_train_schedule", "get_train_alerts": return "Metro-North"
            default: return "Tool call"
            }
        case "delegation": return "Delegated work"
        case "handoff": return "Handed off work"
        default: return nil
        }
    }

    var activityDetail: String? {
        guard let title = activityTitle else { return nil }
        return title + (failed == true ? " failed" : "") + (ms.map { " · " + Self.duration($0) } ?? "")
    }

    static func duration(_ milliseconds: Int) -> String {
        let s = max(0, milliseconds) / 1000
        if s == 0 { return "<1s" }
        return s < 60 ? "\(s)s" : "\(s / 60)m \(s % 60)s"
    }
}

/// The one step running now, as the live row shows it (#14098).
///
/// Why: the transcript showed no sign of work before the answer; the owner
/// wants "Thinking…" while a model call runs and the tool's label while a tool runs.
/// What: set by a `running` model or tool event, cleared by the end of that
/// step, by the first reply text, and by the end of the turn. `start` is the
/// step's own start, so the row's clock runs only while a real step does.
/// Test: `TurnActivityTests.testThinkingThenToolThenThinkingThenClear`.
struct LiveStep: Equatable {
    enum Kind: Equatable { case thinking, tool }
    let kind: Kind
    let label: String
    let start: ContinuousClock.Instant

    /// The label with `phase` dots, 1 to 3; with Reduce Motion always the one ellipsis glyph.
    /// Test: `TurnActivityTests.testThinkingEllipsisMovesGentlyAndStandsStillUnderReduceMotion`.
    static func thinking(phase: Int, reduceMotion: Bool) -> String {
        if reduceMotion { return "Thinking…" }
        return "Thinking" + String(repeating: ".", count: phase % 3 + 1)
    }
}

struct TurnActivity {
    var status = "Sending"
    var steps: [TurnStep] = []
    var timeline = ["Message accepted"]
    /// #14098: the step running now; `nil` before the first model start.
    private(set) var live: LiveStep?
    /// #14098: the first reply text arrived; the live row gives way to the reply.
    private(set) var answering = false

    mutating func receive(_ kind: String, _ event: ChatAPI.Event, at now: ContinuousClock.Instant = .now) {
        switch kind {
        case "connected":
            timeline.append("Connected")
            status = "Waiting for a reply"
        case "progress":
            switch event.state {
            case "dispatched":
                timeline.append("Sent to the assistant")
                status = "With the assistant"
            case "reply_received": status = "Preparing the reply"
            case "saved": status = "Reply saved"
            default: return
            }
        case "chunk":
            if event.text?.isEmpty == false {
                status = "Writing the reply"
                live = nil
                answering = true
            }
        case "failure", "done":
            live = nil
        case "inference", "tool", "delegation", "handoff":
            let step = TurnStep(kind: kind, name: event.name, agent: event.agent, ms: event.ms,
                                failed: event.state == "failed" ? true : nil)
            let title = step.activityTitle ?? "Working"
            if event.state == "running" {
                switch kind {
                case "inference":
                    // #14098: "Thinking…" starts only at a real model start.
                    status = "Thinking…"
                    live = LiveStep(kind: .thinking, label: status, start: now)
                case "tool":
                    status = title == "Tool call" ? "Using a tool" : "Using " + title
                    live = LiveStep(kind: .tool, label: status, start: now)
                default: status = "Coordinating with another assistant"
                }
            } else if event.state == "done" || event.state == "failed" ||
                        (event.state == nil && (kind == "delegation" || kind == "handoff")) {
                steps.append(step)
                if let detail = step.activityDetail { timeline.append(detail) }
                status = step.failed == true ? title + " failed" : "Waiting for a reply"
                // #14098: the step that ended stops its label and its clock.
                if (kind == "inference" && live?.kind == .thinking) || (kind == "tool" && live?.kind == .tool) {
                    live = nil
                }
            }
        default: break
        }
    }
}

private struct Clockwork: View {
    let start: ContinuousClock.Instant?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 24, paused: reduceMotion || start == nil)) { _ in
            let t = start?.duration(to: .now).components
            let angle = reduceMotion ? 0 : (Double(t?.seconds ?? 0) + Double(t?.attoseconds ?? 0) / 1e18) * 45
            ZStack {
                Image(systemName: "gearshape.fill").font(.system(size: 18))
                    .foregroundStyle(Foundry.accent).rotationEffect(.degrees(angle))
                Image(systemName: "gearshape.fill").font(.system(size: 11))
                    .foregroundStyle(Foundry.secondary).rotationEffect(.degrees(-angle + 22.5))
                    .offset(x: 11, y: -8)
            }.frame(width: 30, height: 28)
        }.accessibilityHidden(true)
    }
}

struct ActivityRow: View {
    let title: String
    let details: [String]
    /// #14098: the running step's own start; `nil` shows no clock and stills the gears.
    var start: ContinuousClock.Instant? = nil
    /// #14098: the title is "Thinking…" with a gently moving ellipsis.
    var thinking = false
    @State private var expanded = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                expanded.toggle()
            } label: {
                HStack(spacing: 8) {
                    Clockwork(start: start)
                    if thinking {
                        TimelineView(.periodic(from: .now, by: 0.5)) { context in
                            let phase = Int(context.date.timeIntervalSinceReferenceDate * 2)
                            Text(LiveStep.thinking(phase: phase, reduceMotion: reduceMotion))
                        }
                        .font(.subheadline.weight(.medium))
                        .accessibilityLabel("Thinking")
                    } else {
                        Text(title).font(.subheadline.weight(.medium)).fixedSize(horizontal: false, vertical: true)
                    }
                    if let start {
                        TimelineView(.periodic(from: .now, by: 1)) { _ in
                            let s = Int(start.duration(to: .now).components.seconds)
                            Text(String(format: "%d:%02d", s / 60, s % 60)).monospacedDigit()
                        }.layoutPriority(1)
                    }
                    Image(systemName: expanded ? "chevron.down" : "chevron.right").font(.caption2.bold())
                }.frame(minHeight: 44).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityValue(expanded ? "Expanded" : "Collapsed")
            if expanded {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(details.indices, id: \.self) { i in
                        Label(details[i], systemImage: "circle.circle")
                    }
                }.padding(.leading, 10).padding(.vertical, 3)
            }
        }.font(.footnote).foregroundStyle(Foundry.secondary)
    }
}

/// The transcript's live row for the turn in progress (#14098).
///
/// Why: the status was only in a tooltip, so the transcript showed nothing before the answer.
/// What: shown from the send until the first reply text or the end of the turn. Its
/// title is the running step's label ("Thinking…", a tool's label) or, before any
/// step, the turn's status; the clock runs only while a step runs.
/// Test: `TurnActivityTests.testThinkingThenToolThenThinkingThenClear`.
struct LiveActivityRow: View {
    let store: ChatStore
    let key: ThreadKey
    var body: some View {
        if store.started[key] != nil, store.turnActivity[key]?.answering != true {
            let live = store.turnActivity[key]?.live
            let stopping = store.stopping.contains(key)
            ActivityRow(title: stopping ? "Stopping" : live?.label ?? store.activity[key] ?? "Sending",
                        details: store.turnActivity[key]?.timeline ?? [],
                        start: stopping ? nil : live?.start,
                        thinking: !stopping && live?.kind == .thinking)
                .id(live?.start)
        }
    }
}
