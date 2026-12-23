import SwiftUI

/// Only display event metadata, never a prompt, tool argument, result or model narration.
extension TurnStep {
    var activityTitle: String? {
        switch kind {
        case "inference": return "Model call"
        case "tool":
            switch name?.lowercased() {
            case "gmail", "gmail_read", "gmail_search", "gmail_list_messages": return "Gmail"
            case "slack", "slack_read_thread", "slack_read_channel", "slack_search", "slack_search_messages": return "Slack"
            case "calendar", "calendar_list_events": return "Calendar"
            case "memory_recall", "memory_list": return "Memory lookup"
            case "web_search": return "Web search"
            case "document_read": return "Document reader"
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

struct TurnActivity {
    var status = "Sending"
    var steps: [TurnStep] = []
    var timeline = ["Message accepted"]

    mutating func receive(_ kind: String, _ event: ChatAPI.Event) {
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
            if event.text?.isEmpty == false { status = "Writing the reply" }
        case "inference", "tool", "delegation", "handoff":
            let step = TurnStep(kind: kind, name: event.name, agent: event.agent, ms: event.ms,
                                failed: event.state == "failed" ? true : nil)
            let title = step.activityTitle ?? "Working"
            if event.state == "running" {
                switch kind {
                case "inference": status = "Calling the model"
                case "tool": status = title == "Tool call" ? "Using a tool" : "Using " + title
                default: status = "Coordinating with another assistant"
                }
            } else if event.state == "done" || event.state == "failed" ||
                        (event.state == nil && (kind == "delegation" || kind == "handoff")) {
                steps.append(step)
                if let detail = step.activityDetail { timeline.append(detail) }
                status = step.failed == true ? title + " failed" : "Waiting for a reply"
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
    var start: ContinuousClock.Instant? = nil
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                expanded.toggle()
            } label: {
                HStack(spacing: 8) {
                    Clockwork(start: start)
                    Text(title).font(.subheadline.weight(.medium)).fixedSize(horizontal: false, vertical: true)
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
                    if start != nil { Label(title, systemImage: "clock") }
                }.padding(.leading, 10).padding(.vertical, 3)
            }
        }.font(.footnote).foregroundStyle(Foundry.secondary)
    }
}

struct LiveActivityRow: View {
    let store: ChatStore
    let key: ThreadKey
    var body: some View {
        if let start = store.started[key] {
            ActivityRow(title: store.stopping.contains(key) ? "Stopping" : store.activity[key] ?? "Sending",
                        details: store.turnActivity[key]?.timeline ?? [], start: start)
                .id(start)
        }
    }
}
