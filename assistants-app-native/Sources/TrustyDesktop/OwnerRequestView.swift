import SwiftUI

/// A finished or arriving reply with its `ta-request` blocks drawn as questions (#14331).
///
/// Why: both apps drew the block's JSON as text.
/// What: `prose` draws the reply text as each app did before; a reply without a block is one such piece, unchanged.
/// Test: `OwnerRequestTests`.
struct ReplyBody<Prose: View>: View {
    let message: Message
    let streaming: Bool
    var store: ChatStore? = nil
    var key: ThreadKey? = nil
    @ViewBuilder let prose: (String) -> Prose

    var body: some View {
        let parts = ReplyPart.parts(of: message.text, request: message.request, streaming: streaming)
        VStack(alignment: .leading, spacing: 12) {
            ForEach(parts.indices, id: \.self) { i in
                switch parts[i] {
                case .prose(let text):
                    if parts.count == 1 { prose(text) }
                    else if !text.allSatisfy(\.isWhitespace) { prose(text.trimmingCharacters(in: .newlines)) }
                case .question(let request):
                    OwnerRequestBlock(request: request, store: store, key: key, turn: message.replyTurnID ?? message.id)
                        .id(request.id)
                case .unanswerable(let question):
                    RequestCard {
                        Text(verbatim: question)
                        RequestNote(text: ReplyPart.unanswerableText)
                    }
                case .unrunnable(let question):
                    RequestCard {
                        Text(verbatim: question)
                        RequestNote(text: ReplyPart.unrunnableText)
                    }
                case .arriving: RequestNote(text: ReplyPart.arrivingText)
                case .unreadable: RequestNote(text: ReplyPart.unreadableText)
                }
            }
        }
    }
}

struct RequestNote: View {
    let text: String
    var body: some View { Text(verbatim: text).font(.callout).foregroundStyle(Foundry.secondary) }
}

private struct RequestCard<Content: View>: View {
    @ViewBuilder let content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: 12) { content }
            .padding(16).frame(maxWidth: .infinity, alignment: .leading)
            .background(Foundry.raised, in: RoundedRectangle(cornerRadius: 16))
    }
}

/// One stored question with its form, its answers or its dismissal.
///
/// What: every string of the assistant is set verbatim: no Markdown, no links. The owner's input stays when
/// the server refuses it. Only Send answer and Dismiss contact the server. Dismiss closes the question for good and,
/// as on the web page, asks nothing first. So it stands away from every choice: extra space above the buttons, and
/// Dismiss at the far end of their row or, where the row is too wide for the text size, last on a line of its own.
/// Test: `OwnerRequestTests`.
struct OwnerRequestBlock: View {
    let request: OwnerRequest
    let store: ChatStore?
    let key: ThreadKey?
    let turn: String
    #if os(iOS)
    @Environment(ShortcutRunner.self) private var shortcuts: ShortcutRunner?
    #endif
    @State private var answers: [String: OwnerRequest.Value] = [:]
    @State private var note: String?

    var body: some View {
        RequestCard {
            Text(verbatim: request.question).accessibilityAddTraits(.isHeader)
            if let shortcut = request.shortcut { ShortcutRows(rows: ShortcutRows.offer(shortcut)) }
            #if os(iOS)
            if let shortcuts, let store, shortcuts.run?.turn == turn {
                problem
                ShortcutProgress(runner: shortcuts, store: store) { dismissButton }
            } else { state }
            #else
            state
            #endif
        }
    }

    @ViewBuilder private var state: some View {
        switch request.status {
        case .open where request.shortcut != nil:
            problem
            #if os(iOS)
            if let shortcuts, let store, let key {
                ShortcutOffer(runner: shortcuts, request: request, store: store, key: key, turn: turn) { dismissButton }
            } else { RequestNote(text: "Connect to your Mac to run this.") }
            #else
            RequestNote(text: request.claimed == true ? ShortcutRows.elsewhere : "Run this on your iPhone or iPad.")
            dismissButton.disabled(store?.settling.contains(turn) != false)
            #endif
        case .open:
            ForEach(request.fields, id: \.name) { field($0) }
            problem
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 0) { sendButton; Spacer(minLength: 24); dismissButton }
                VStack(alignment: .leading, spacing: 24) { sendButton; dismissButton }
            }
            .padding(.top, 12)
            #if os(iOS)
            .controlSize(.large)
            #endif
            .disabled(store?.settling.contains(turn) != false)
        case .answered where request.shortcut != nil:
            problem
            ShortcutRows(rows: ShortcutRows.result(request.values))
            if request.unread == true {
                RequestNote(text: "Not read yet: the assistant has not read this result.")
                Button("Send result again") { act { await $0.resendResult(turn, in: $1) } }
                    .buttonStyle(.borderedProminent).disabled(store?.settling.contains(turn) != false)
            } else if unread {
                RequestNote(text: "The assistant has not replied to this result yet.")
                Button("Get the reply") { act { await $0.readResult(turn, in: $1) } }
                    .buttonStyle(.bordered).disabled(store?.settling.contains(turn) != false)
            }
        case .answered:
            problem
            RequestNote(text: unread ? ChatStore.answerUnread : "Answered")
            ForEach(request.fields, id: \.name) { field in
                VStack(alignment: .leading, spacing: 2) {
                    RequestNote(text: field.label)
                    Text(verbatim: shown(request.values?[field.name]))
                }.accessibilityElement(children: .combine)
            }
        case .dismissed:
            problem
            RequestNote(text: "Dismissed")
        }
    }

    private var sendButton: some View {
        Button("Send answer") { act { await $0.answerRequest(turn, in: $1, with: answers) } }
            .buttonStyle(.borderedProminent)
    }

    private var dismissButton: some View {
        Button("Dismiss") { act { await $0.dismissRequest(turn, in: $1) } }
            .buttonStyle(.bordered)
            .accessibilityHint("Closes the question for good.")
    }

    /// The note that still holds: once the question is closed, an earlier "open again" or "not sent" is out of date.
    static func current(_ note: String?, _ status: OwnerRequest.Status) -> String? {
        status == .open || note == ChatStore.decidedElsewhere ? note : nil
    }

    @ViewBuilder private var problem: some View {
        if let note = Self.current(note, request.status) { Text(verbatim: note).font(.callout).foregroundStyle(Foundry.accent) }
    }

    private var unread: Bool {
        guard let store, let key else { return false }
        return store.awaitsReply(request, in: key)
    }

    private func act(_ action: @escaping @MainActor (ChatStore, ThreadKey) async -> String?) {
        guard let store, let key else { return }
        note = nil
        Task { note = await action(store, key) }
    }

    private func shown(_ value: OwnerRequest.Value?) -> String {
        switch value {
        case .text(let text)?: text
        case .flag(let on)?: on ? "Yes" : "No"
        case .blank?, nil: "(left blank)"
        }
    }

    @ViewBuilder private func field(_ field: OwnerRequest.Field) -> some View {
        let label = field.label + (field.required ? " (required)" : "")
        switch field.kind {
        case .bool:
            Toggle(isOn: Binding { answers[field.name] == .flag(true) } set: { answers[field.name] = .flag($0) }) {
                Text(verbatim: label)
            }
        case .text:
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: label)
                TextField("", text: Binding {
                    if case .text(let text)? = answers[field.name] { text } else { "" }
                } set: { answers[field.name] = .text($0) }, prompt: Text("Your answer"))
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel(Text(verbatim: label))
            }
        case .choice:
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: label)
                ForEach(Array((field.choices ?? []).enumerated()), id: \.offset) { _, choice in
                    let picked = answers[field.name] == .text(choice)
                    Button { answers[field.name] = .text(choice) } label: {
                        Label { Text(verbatim: choice).multilineTextAlignment(.leading) } icon: {
                            Image(systemName: picked ? "largecircle.fill.circle" : "circle")
                                .foregroundStyle(picked ? Foundry.accent : Foundry.secondary)
                        }
                        #if os(iOS)
                        .frame(minHeight: 44)
                        #endif
                        .frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(picked ? .isSelected : [])
                }
            }.accessibilityElement(children: .contain)
        }
    }
}
