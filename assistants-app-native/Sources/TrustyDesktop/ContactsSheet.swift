#if os(macOS)
import SwiftUI

/// The sheet behind "Sync contacts" in the settings (#14462).
///
/// What: what is read and from which account, the numbers of the preview, and a second tap to write.
/// Test: `ContactsSyncTests`; pictures from `testTheSheetInEachState`.
struct ContactsSheet: View {
    @State private var sync: ContactsSync
    @State private var asking: Bool
    @Environment(\.dismiss) private var dismiss

    init(sync: ContactsSync, asking: Bool = false) {
        _sync = State(wrappedValue: sync)
        _asking = State(wrappedValue: asking)
    }

    static let why = "This reads the names, email addresses, phone numbers, companies and job titles of one account, and adds them to your assistant’s knowledge on this Mac. It reads no notes, pictures or birthdays. You see the numbers first; nothing is written before you confirm."
    static let allow = "This app may not read your contacts. To allow it, open System Settings, Privacy & Security, Contacts, and switch on Trusty Assistants. Then open this window again."
    static let some = "macOS shares only some of your contacts with this app, so the numbers are small. You can change that in System Settings, Privacy & Security, Contacts."

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Sync contacts").font(.title2.bold())
                    Text(SettingScope.thisMac.label).font(.callout).foregroundStyle(Foundry.secondary)
                }
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction).disabled(sync.writing)
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 14) { content }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(24)
        .background(Foundry.canvas).foregroundStyle(Foundry.text).tint(Foundry.accent)
        .workspaceDecision("Undo the last sync? Entries that it added are removed, and changed ones are put back.", active: asking) {
            Button("Undo last sync", role: .destructive) {
                asking = false
                Task { await sync.undo() }
            }
            Button("Keep it") { asking = false }
        }
        .frame(minWidth: 560, minHeight: 480) // Around the question too: it takes room from the list, not from the window.
        .interactiveDismissDisabled(sync.writing)
        .task { await sync.open() }
        .onDisappear { sync.close() }
    }

    @ViewBuilder private var content: some View {
        if sync.step == .refused { Text(Self.allow) } else {
            LabeledContent("Account", value: sync.account?.label ?? ContactAccount.rule)
            if let assistant = sync.assistant { LabeledContent("Assistant", value: AssistantName.display(assistant)) } // #14907
            if !sync.unread.isEmpty {
                Text("Not read: " + sync.unread.joined(separator: ", ")).font(.callout).foregroundStyle(Foundry.secondary)
            }
            if sync.limited { Text(Self.some).foregroundStyle(Foundry.accent) }
            if let problem = sync.problem { Text(problem).foregroundStyle(Foundry.accent) }
            switch sync.step {
            case .start:
                Text(Self.why)
                HStack { readButton("Read contacts").buttonStyle(.borderedProminent); undoButton }.disabled(sync.opening)
            case .reading(let what), .writing(let what): ProgressView(what)
            case .preview(let report):
                Text("Preview for \(AssistantName.display(report.assistant)). Nothing is written yet.") // #14907
                    .font(.headline)
                numbers(report.rows)
                HStack {
                    if report.writes {
                        Button("Write to \(AssistantName.display(report.assistant))") { Task { await sync.write() } }.buttonStyle(.borderedProminent)
                    } else { Text("Everything is up to date.") }
                    readButton("Read again")
                    undoButton
                }
            case .written(let report):
                Text("Written to \(AssistantName.display(report.assistant)).") // #14907
                    .font(.headline)
                numbers(report.rows)
                HStack { readButton("Read again"); undoButton }
            case .undone(let undone):
                Text("The last sync to \(AssistantName.display(undone.assistant)) is undone.") // #14907
                    .font(.headline)
                numbers(undone.rows)
                readButton("Read again")
            case .refused: EmptyView()
            }
        }
    }

    private func readButton(_ title: String) -> some View { Button(title) { Task { await sync.read() } } }

    @ViewBuilder private var undoButton: some View {
        if sync.lastRun != nil { Button("Undo last sync…") { asking = true } }
    }

    private func numbers(_ rows: [(String, Int)]) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(rows, id: \.0) { row in
                LabeledContent(row.0) { Text(row.1.formatted()).monospacedDigit() }
            }
        }.padding(14).background(Foundry.card, in: RoundedRectangle(cornerRadius: 12))
    }
}
#endif
