import SwiftUI

/// Text that came into a conversation without a question there: a scheduled run or an answer of the Architect (#14492).
///
/// Why: the chat server lists these beside the turns, and the apps showed none of them.
/// What: the label says whose text it is. Reading an entry never fails, so one of a kind that this app does not know, or
/// one that it cannot read, is shown and does not cost the conversation.
/// Test: `PostedMessageTests`.
struct SavedPost: Decodable, Equatable {
    static let unreadable = "This entry can’t be shown here. Open the conversation in the web chat to read it."
    let at: Date?
    let label: String
    let text: String

    private struct Check: Decodable { let title: String?; let failed: Bool? }
    private enum Keys: String, CodingKey { case at, answer, plan, check, architect }

    init(label: String, text: String) {
        at = nil
        self.label = label
        self.text = text
    }

    init(from decoder: any Decoder) {
        let box = try? decoder.container(keyedBy: Keys.self)
        func value<T: Decodable>(_ key: Keys) -> T? { try? box?.decode(T.self, forKey: key) }
        let time: String? = value(.at), answer: String? = value(.answer), plan: String? = value(.plan)
        let architect: Bool? = value(.architect), check: Check? = value(.check)
        at = time.flatMap(Self.date)
        text = answer.flatMap { $0.allSatisfy(\.isWhitespace) ? nil : $0 } ?? Self.unreadable
        label = if architect == true { "Answer from the Architect" }
            else if let check { "Scheduled check" + (check.failed == true ? " failed" : "") + (check.title.map { " · " + $0 } ?? "") }
            else if plan != nil { "Scheduled task" }
            else { "Automatic message" }
    }

    /// RFC 3339; the server may write up to nine digits of a second.
    private static func date(_ text: String) -> Date? {
        ISO8601DateFormatter().date(from: text.replacing(/\.\d+/, with: ""))
    }
}

extension ChatAPI {
    /// One thread as the chat server sends it. An older server sends no `scheduled`.
    struct History: Decodable {
        let turns: [SavedTurn]
        let posts: [SavedPost]
        private enum Keys: String, CodingKey { case turns, scheduled }

        init(from decoder: any Decoder) throws {
            let box = try decoder.container(keyedBy: Keys.self)
            turns = try box.decode([SavedTurn].self, forKey: .turns)
            if (try? box.decodeNil(forKey: .scheduled)) ?? true { posts = [] } else {
                let list = (try? box.decode([SavedPost?].self, forKey: .scheduled)) ?? [nil]
                posts = list.map { $0 ?? SavedPost(label: "Automatic message", text: SavedPost.unreadable) }
            }
        }

        /// The turns, with each post before the first turn that is newer than it. A post without a time is last.
        var messages: [Message] {
            var used: [String: Int] = [:]
            var left = posts.sorted { ($0.at ?? .distantFuture) < ($1.at ?? .distantFuture) }.map { post -> Message in
                let time = post.at.map { String($0.timeIntervalSince1970) } ?? "-"
                used[time, default: 0] += 1
                return Message(id: "posted.\(time).\(used[time] ?? 0)", fromUser: false, text: post.text, submittedAt: post.at, posted: post.label)
            }[...]
            var rows: [Message] = []
            for turn in turns {
                while let at = turn.at, let time = left.first?.submittedAt?.timeIntervalSince1970, time < at { rows.append(left.removeFirst()) }
                rows += turn.messages
            }
            return rows + left
        }
    }
}

/// A post in the conversation: its label and time, then its text as any reply is drawn.
///
/// What: no question card, no speech, rating or fork: it is no reply to a turn. A `ta-request` block in it stays text.
struct PostedMessage<Prose: View>: View {
    let label: String
    let message: Message
    @ViewBuilder let prose: (String) -> Prose

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(verbatim: label + (message.submittedAt.map { " · " + $0.formatted(date: .abbreviated, time: .shortened) } ?? ""))
                .font(.callout.weight(.semibold)).foregroundStyle(Foundry.secondary)
                .accessibilityAddTraits(.isHeader)
            prose(message.text)
        }
        .padding(.leading, 14)
        .overlay(alignment: .leading) { Capsule().fill(Foundry.accent).frame(width: 3) }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
