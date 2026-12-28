import SwiftUI

/// Buttons one beside the other, or one below the other where the text is too large. The second closes something.
private struct CardButtons<First: View, Second: View>: View {
    @ViewBuilder let first: First
    @ViewBuilder let second: Second
    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 0) { first; Spacer(minLength: 24); second }
            VStack(alignment: .leading, spacing: 24) { first; second }
        }
        .controlSize(.large).padding(.top, 12)
    }
}

private struct CardProblem: View {
    let text: String?
    var body: some View {
        if let text {
            Text(verbatim: text).font(.callout).foregroundStyle(Foundry.accent)
                .onChange(of: text, initial: true) { AccessibilityNotification.Announcement(text).post() }
        }
    }
}

/// Below the name and the whole text of an open offer: Run, or why there is none (#14459).
///
/// What: Run stands after the text, so the owner passes all of it first. Only a name of the owner's own list has it.
/// Test: `PhoneShortcutTests`, pictures from `PhoneShortcutPictureTests`.
struct ShortcutOffer<Dismiss: View>: View {
    let runner: ShortcutRunner
    let request: OwnerRequest
    let store: ChatStore
    let key: ThreadKey
    let turn: String
    @ViewBuilder let dismiss: Dismiss
    @State private var note: String?

    enum Way: Equatable { case run, unlisted, elsewhere, started }
    static func way(_ request: OwnerRequest, turn: String, runner: ShortcutRunner) -> Way {
        if runner.hasStarted(turn) { return .started }
        guard runner.offers(request, turn: turn) else { return .elsewhere }
        return request.shortcut.flatMap { runner.listed($0.name) } == nil ? .unlisted : .run
    }

    var body: some View {
        let way = Self.way(request, turn: turn, runner: runner)
        switch way {
        case .run: RequestNote(text: "Run opens the Shortcuts app with this text. The result comes back to this conversation by itself.")
        case .unlisted: RequestNote(text: "This name is not in the list of this device. To allow it, add it in Settings, Shortcuts.")
        case .elsewhere: RequestNote(text: ShortcutRows.elsewhere)
        case .started: RequestNote(text: ShortcutRunner.before + " You can send the result as unknown.")
        }
        CardProblem(text: note)
        CardButtons {
            if way == .run {
                let unkept = note == ShortcutRunner.unkept
                Button(unkept ? "Run anyway" : "Run shortcut") {
                    note = nil
                    Task { note = await runner.start(request, of: turn, in: key, store: store, unkept: unkept) }
                }
                .buttonStyle(.borderedProminent).accessibilityHint("Opens the Shortcuts app.")
            } else if way == .started {
                Button("Send result") {
                    note = nil
                    Task { note = await runner.giveUp(request, of: turn, in: key, store: store) }
                }.buttonStyle(.borderedProminent)
            }
        } second: { dismiss }
        .disabled(runner.starting || store.settling.contains(turn))
    }
}

/// The run of this card from the jump until the assistant has the result.
/// Test: `PhoneShortcutTests`, pictures from `PhoneShortcutPictureTests`.
struct ShortcutProgress<Dismiss: View>: View {
    let runner: ShortcutRunner
    let store: ChatStore
    @ViewBuilder let dismiss: Dismiss

    var body: some View {
        if let result = runner.run?.result {
            ShortcutRows(rows: ShortcutRows.result(["result": .text(result.rawValue), "output": .text(runner.output ?? "")]))
                .onChange(of: result, initial: true) { AccessibilityNotification.Announcement("Shortcut: " + result.label).post() }
            if runner.sending { RequestNote(text: "Sending the result to the assistant…") } else { choice }
        } else {
            if runner.overdue {
                CardProblem(text: "No answer from Shortcuts yet")
                RequestNote(text: "The shortcut may still run. Its answer counts until something is sent.")
                CardButtons {
                    Button("Keep waiting") { runner.keepWaiting() }.buttonStyle(.borderedProminent)
                } second: { unknownButton }
            } else {
                RequestNote(text: "Waiting for the answer from Shortcuts.")
                unknownButton.controlSize(.large)
            }
        }
    }

    private var unknownButton: some View {
        Button("Send as unknown") { runner.sendUnknown() }.buttonStyle(.bordered)
            .accessibilityHint("Tells the assistant that no answer came.")
    }

    @ViewBuilder private var choice: some View {
        let open = runner.run.flatMap { store.request($0.turn, in: $0.key) }?.status == .open
        CardProblem(text: runner.problem)
        if runner.output == nil { CardProblem(text: ShortcutRunner.lost) }
        if runner.tooLarge, let output = runner.output {
            CardProblem(text: "The output has \(OwnerShortcut.count(output)) characters. That is too much to send: at most \(OwnerShortcut.maxText), and fewer with many special ones.")
        }
        if !open {
            Button("Close") { runner.forget() }.buttonStyle(.bordered).controlSize(.large)
        } else if runner.problem != nil || runner.output == nil || runner.tooLarge {
            CardButtons {
                Button(runner.tooLarge ? "Send the first part" : "Send result") { Task { await runner.sendNow(in: store) } }
                    .buttonStyle(.borderedProminent)
            } second: { dismiss }
            .disabled(runner.run.map { store.busy.contains($0.key) || store.settling.contains($0.turn) } ?? true)
        } else { RequestNote(text: "The result goes to the assistant when its reply ends.") }
    }
}

/// Gives a missing answer its short time after an unlock, puts an unsent message back, and sends a known result by itself.
struct ShortcutDelivery: ViewModifier {
    let runner: ShortcutRunner
    let store: ChatStore

    func body(content: Content) -> some View {
        content
            .task { await runner.awaitAnswer() }
            // A task of its own: a change of the moment must not cancel a delivery that runs.
            .onChange(of: runner.moment(in: store), initial: true) {
                Task {
                    await runner.putBack(in: store)
                    await runner.deliver(in: store)
                }
            }
            .alert(runner.draftNote ?? "", isPresented: Binding(get: { runner.draftNote != nil }, set: { if !$0 { runner.draftNote = nil } })) {
                Button("OK") {}
            }
    }
}
