import SwiftUI

struct ConversationView: View {
    @Bindable var model: ConversationModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Label(model.replyNotice, systemImage: "info.circle").font(.footnote)
                ForEach(model.messages) { MessageRow(message: $0) }
                ForEach($model.drafts) { $draft in
                    DraftCard(draft: $draft, send: { Task { await model.send(draft.id) } },
                              discard: { model.discard(draft.id) })
                }
                ForEach(model.waiting) { WaitingRow(turn: $0) }
                if !model.liveText.isEmpty {
                    Text(model.liveText).italic().accessibilityLabel("Hearing: \(model.liveText)")
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
        }
        .defaultScrollAnchor(.bottom)
        .safeAreaInset(edge: .bottom) {
            VStack {
                Text(model.isAnswering ? "\(model.activity.title) Waiting for the answer." : model.activity.title).font(.subheadline)
                if model.activity == .speaking || model.activity == .replyPaused {
                    Button("Stop the reply", systemImage: "speaker.slash") { Task { await model.stopReply() } }
                        .buttonStyle(.bordered)
                }
                if !model.microphone.state.isRunning {
                    Toggle("Wait for “\(ConversationModel.wakePhrase.title)”", isOn: $model.usesWakePhrase)
                    if model.usesWakePhrase {
                        Text("Start waiting opens the microphone and keeps the screen on. Say the phrase in English after a short pause. What is said before it is not kept or sent.")
                            .font(.footnote)
                        Button(action: model.startWaiting) {
                            Label("Start waiting", systemImage: "ear").frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.large)
                        .accessibilityHint("Opens the microphone")
                    }
                }
                MicrophoneButton(state: model.microphone.state, startTitle: "Start conversation",
                                 start: model.start, stop: { await model.stop() })
            }
            .padding()
            .background(.bar)
        }
    }
}

extension ConversationModel.Activity {
    var title: String {
        switch self {
        case .idle: "After the start, each turn is sent when you pause."
        case .waiting: "Waiting for “\(ConversationModel.wakePhrase.title)”. Nothing else counts."
        case .listening: "Listening. A pause sends your turn."
        case .speaking: "Speaking the reply. Speak to interrupt."
        case .replyPaused: "Reply paused. Listening for you."
        }
    }
}

extension Message.Author {
    var title: String {
        switch self {
        case .user: "You"
        case .reply: "Your assistant"
        case .localTest: "Local test reply"
        }
    }
}

private struct MessageRow: View {
    let message: Message

    var body: some View {
        VStack(alignment: .leading) {
            Text(message.author.title).font(.caption).foregroundStyle(.secondary)
            Text(message.text).textSelection(.enabled)
        }
        .accessibilityElement(children: .combine)
    }
}

/// A turn that is sent after the answers before it, or stays as a card when the user stops.
private struct WaitingRow: View {
    let turn: Draft

    var body: some View {
        VStack(alignment: .leading) {
            Text("You, waiting to be sent").font(.caption).foregroundStyle(.secondary)
            Text(turn.text)
        }
        .accessibilityElement(children: .combine)
    }
}

/// A turn that is held: the user may edit, send or discard it.
private struct DraftCard: View {
    @Binding var draft: Draft
    let send: @MainActor () -> Void
    let discard: @MainActor () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(draft.wasSent ? "Sent, but no answer came. Send sends it again." : "Not sent").font(.caption).foregroundStyle(.secondary)
            if let refusal = draft.refusal { Label(refusal, systemImage: "hand.raised") }
            if draft.mayBeEcho { Label("May be an echo of the reply", systemImage: "waveform.badge.exclamationmark") }
            if draft.repeatsReply { Label("Repeats words of the reply", systemImage: "repeat") }
            if !draft.isComplete { Label("May be incomplete", systemImage: "scissors") }
            TextField("Turn", text: $draft.text, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel(draft.wasSent ? "Turn, not answered" : "Turn, not sent")
            ViewThatFits {
                HStack { actions }
                VStack(alignment: .leading) { actions }
            }
        }
        .padding()
        .background(.fill.tertiary, in: .rect(cornerRadius: 12))
    }

    @ViewBuilder private var actions: some View {
        Button("Send", systemImage: "paperplane.fill", action: send)
            .buttonStyle(.borderedProminent)
            .disabled(!draft.canSend)
        Button("Discard", systemImage: "trash", role: .destructive, action: discard)
            .buttonStyle(.bordered)
    }
}
