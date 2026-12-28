import SwiftUI

/// The shortcuts this device may run for an assistant, and the last runs (#14459).
///
/// Why: only the owner decides which shortcuts an assistant can offer, and only on this device.
/// What: the owner's list of names, and the time, name and result of the last runs. Neither leaves the device.
/// Test: `PhoneShortcutTests`, pictures from `PhoneShortcutPictureTests`.
struct ShortcutSettings: View {
    let runner: ShortcutRunner
    @State private var typed = ""
    @State private var problem: String?
    @State private var confirming = false
    @State private var stopping = false

    var body: some View {
        Form {
            Section {
                ForEach(runner.names, id: \.self) { name in
                    HStack {
                        Text(verbatim: name)
                        Spacer()
                        Button { problem = runner.remove(name) } label: {
                            Image(systemName: "trash").frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
                        }
                        .buttonStyle(.borderless).accessibilityLabel(Text(verbatim: "Remove " + name))
                    }
                }
                TextField("Name of a shortcut", text: $typed).autocorrectionDisabled().onSubmit(add)
                Button("Add", action: add).disabled(typed.isEmpty)
                if let problem { Text(verbatim: problem).font(.callout).foregroundStyle(Foundry.accent) }
            } header: { Text("Allowed shortcuts") } footer: {
                Text("Type each name as it stands in the Shortcuts app. An assistant can offer only these, and each run needs your tap. If you rename a shortcut there, change it here.")
            }
            if let run = runner.run {
                Section("Open run") {
                    Text(verbatim: run.name)
                    Button("Stop this run", role: .destructive) { stopping = !runner.stopRun() }
                }
            }
            Section {
                if runner.entries.isEmpty { Text("No runs").foregroundStyle(Foundry.secondary) }
                ForEach(runner.entries) { entry in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(verbatim: entry.name)
                        Text(entry.at.formatted(date: .abbreviated, time: .shortened) + ", " + entry.result.label)
                            .font(.callout).foregroundStyle(Foundry.secondary)
                    }.accessibilityElement(children: .combine)
                }
                if !runner.entries.isEmpty { Button("Delete the list of runs", role: .destructive) { confirming = true } }
            } header: { Text("Last runs") } footer: {
                Text("Time, name and result of the last \(ShortcutRunner.maxEntries) runs, only on this device.")
            }
        }
        .navigationTitle("Shortcuts")
        .confirmationDialog("The result of this run was not sent yet", isPresented: $stopping, titleVisibility: .visible) {
            Button("Stop and lose the result", role: .destructive) { _ = runner.stopRun(confirmed: true) }
        }
        .confirmationDialog("Delete the list of runs?", isPresented: $confirming) {
            Button("Delete", role: .destructive) { problem = runner.deleteEntries() }
        }
    }

    private func add() {
        problem = runner.add(typed)
        if problem == nil { typed = "" }
    }
}
