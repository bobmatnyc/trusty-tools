import SwiftUI

/// #14212: which assistants or device a setting applies to.
enum SettingScope: Equatable {
    case allAssistants, thisMac, project, assistant(String)

    #if os(macOS)
    private static let device = "This Mac"
    #else
    private static let device = "This device"
    #endif

    var label: String {
        switch self {
        case .allAssistants: "All assistants"
        case .thisMac: Self.device
        case .project: "One project and its assigned assistants"
        case .assistant(let name): "Only " + AssistantName.display(name)
        }
    }
}

struct SettingHeader: View {
    let title: String
    let scope: SettingScope?

    var body: some View {
        #if os(macOS)
        HStack(alignment: .firstTextBaseline) {
            Text(title)
            Spacer()
            if let scope { Text(scope.label).font(.caption).foregroundStyle(Foundry.secondary) }
        }.accessibilityElement(children: .combine).accessibilityAddTraits(.isHeader)
        #else
        Text(title)
        #endif
    }
}

struct WorkspaceSettings: View {
    let store: ChatStore
    let close: () -> Void
    var lock: (() -> Void)? = nil
    @State private var service: ChatAPI.Agents?
    @State private var problem: String?
    @State private var revision = 0
    @State private var profileBusy = false
    @State private var dirtyProfile = false
    @State private var discard = false
    @State private var lockAfterClosing = false
    @State private var chosenAssistant: String?
    private var activeAssistant: String? {
        #if os(macOS)
        // #14212: an assistant without a thread has no selection but is still the active one.
        chosenAssistant ?? store.activeAssistant ?? service?.default
        #else
        chosenAssistant ?? store.selection?.assistant ?? service?.default
        #endif
    }
    #if os(macOS)
    @State private var showingDevices = false
    @State private var showingUsage = false
    @State private var showingContacts = false
    #endif

    @ViewBuilder var body: some View {
        #if os(macOS)
        ZStack {
            // #14909: disabled under the devices page, whose Done holds Escape.
            profile.opacity(showingDevices ? 0 : 1).disabled(showingDevices)
                .allowsHitTesting(!showingDevices).accessibilityHidden(showingDevices)
            if showingDevices { PairedDevicesView(api: store.api, assistants: store.assistants) { showingDevices = false } }
        }
        .sheet(isPresented: $showingUsage) { DesktopUsage(api: store.api) }
        .sheet(isPresented: $showingContacts) { ContactsSheet(sync: ContactsSync(api: store.api, book: AppleContacts())) }
        #else
        profile
        #endif
    }

    private var profile: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "Account settings", close: { leave(locking: false) }) { EmptyView() }
            Divider()
            Form {
                ProfileSettings(api: store.api, dirty: $dirtyProfile, busy: $profileBusy) { store.userName = $0 }
                #if os(macOS)
                Section {
                    Button("Usage costs") { showingUsage = true }
                } header: { SettingHeader(title: "Usage", scope: .allAssistants) }
                Section {
                    Button("Sync contacts…") { showingContacts = true } // #14462
                    Text("From one account: " + ContactAccount.rule).font(.callout).foregroundStyle(Foundry.secondary)
                } header: { SettingHeader(title: "Contacts", scope: .thisMac) }
                Section {
                    ConversationTextSize()
                } header: { SettingHeader(title: "Text size", scope: .thisMac) }
                DictationSettings() // #14631
                #endif
                Section {
                    if let service {
                        LabeledContent("Assistant directory", value: "Available")
                        if let label = service.label, !label.isEmpty {
                            LabeledContent("Service build", value: label)
                        }
                    } else if let problem {
                        Text(problem).foregroundStyle(Foundry.secondary)
                        Button("Retry connection") { revision += 1 }
                    } else {
                        ProgressView("Checking connection…")
                    }
                } header: { SettingHeader(title: "Chat service", scope: .allAssistants) }
                Section {
                    if let activeAssistant {
                        let options = Set(store.assistants + [activeAssistant]).sorted()
                        Picker("Assistant", selection: Binding(get: { activeAssistant }, set: { chosenAssistant = $0 })) {
                            ForEach(options, id: \.self) { Text(AssistantName.display($0)).tag($0) }
                        }
                        AssistantSignIns(api: store.api, assistant: activeAssistant).id(activeAssistant)
                    }
                } header: { SettingHeader(title: "Sign-ins", scope: activeAssistant.map(SettingScope.assistant)) }
                Section {
                    #if os(macOS)
                    Button("Paired devices") { showingDevices = true }
                    #endif
                    if lock != nil {
                        Button("Lock session", systemImage: "lock") { leave(locking: true) }
                            .disabled(profileBusy)
                    }
                } header: { SettingHeader(title: "Devices and security", scope: .thisMac) }

            }
            .formStyle(.grouped).scrollContentBackground(.hidden)
        }
        .foregroundStyle(Foundry.text).tint(Foundry.accent).background(Foundry.canvas)
        .task(id: revision) {
            service = nil
            problem = nil
            do {
                let directory = try await store.api.agents()
                try Task.checkCancellation()
                service = directory
            } catch {
                if !Task.isCancelled { problem = error.localizedDescription }
            }
        }
        .workspaceDecision("Discard profile edits?", active: discard) {
            Button("Discard", role: .destructive) {
                close()
                if lockAfterClosing { lock?() }
            }
            Button("Keep editing") { discard = false }
        }
    }

    private func leave(locking: Bool) {
        guard !profileBusy else { return }
        if dirtyProfile {
            lockAfterClosing = locking
            discard = true
        } else {
            close()
            if locking { lock?() }
        }
    }
}

private struct ProfileSettings: View {
    let api: ChatAPI
    @Binding var dirty: Bool
    @Binding var busy: Bool
    let named: (String) -> Void
    @State private var original: TAProfile?
    @State private var fields: [TAProfile.Field: String] = [:]
    @State private var problem: String?
    @State private var confirmReload = false
    @State private var revision = 0
    @State private var saved = false
    @State private var loading = false

    var body: some View {
        Section {
            if original != nil {
                ForEach(TAProfile.Field.allCases, id: \.self) { field in
                    LabeledContent(field.title) {
                        TextField(field.title, text: Binding(get: { fields[field] ?? "" }, set: {
                            fields[field] = $0
                            dirty = fields != original?.fields
                            saved = false
                        }))
                        .labelsHidden()
                        .accessibilityLabel(field.title)
                        .accessibilityIdentifier("profile." + field.rawValue)
                    }
                }
                HStack {
                    Button("Save profile") { Task { await save() } }
                        .disabled(!dirty || busy)
                    Button("Reload") {
                        if dirty { confirmReload = true } else { revision += 1 }
                    }
                    if saved { Text("Saved").foregroundStyle(.secondary) }
                }.buttonStyle(.borderless)
                if confirmReload {
                    Text("Discard edits and reload the profile?")
                    HStack {
                        Button("Keep editing") { confirmReload = false }
                        Button("Discard and reload", role: .destructive) { confirmReload = false; revision += 1 }
                    }.buttonStyle(.borderless)
                }
            } else if problem == nil {
                ProgressView("Loading profile…")
            }
            if let problem {
                Text(problem).font(.callout).foregroundStyle(.secondary)
                if original == nil { Button("Retry profile") { revision += 1 } }
            }
        } header: { SettingHeader(title: "User info", scope: .allAssistants) }
        .disabled(busy || loading)
        .task(id: revision) {
            loading = true
            problem = nil
            defer { loading = false }
            do {
                let result = try await api.readProfile()
                try Task.checkCancellation()
                replace(with: result)
            } catch { if !Task.isCancelled { problem = error.localizedDescription } }
        }

    }

    private func replace(with result: TAProfile) {
        original = result
        named(result.name)
        fields = result.fields
        dirty = false
        problem = nil
        saved = false
    }

    private func save() async {
        guard let original, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            replace(with: try await api.saveProfile(original, fields: fields))
            saved = true
        } catch { problem = error.localizedDescription }
    }
}

struct AssistantSignIns: View {
    let api: ChatAPI
    let assistant: String
    @State private var accounts: [TASignIns.Account]?
    @State private var problem: String?

    var body: some View {
        Group {
            if let accounts {
                if accounts.isEmpty { Text("No linked accounts").foregroundStyle(.secondary) }
                ForEach(accounts.indices, id: \.self) { index in
                    let account = accounts[index]
                    LabeledContent {
                        VStack(alignment: .trailing) {
                            Text(account.state.replacingOccurrences(of: "_", with: " ").capitalized)
                            if let cause = account.cause { Text(cause).font(.caption) }
                        }
                    } label: {
                        Text(account.provider)
                        Text(account.identity)
                    }
                }
            } else if let problem {
                Text(problem).foregroundStyle(.secondary)
                Button("Retry sign-ins") { self.problem = nil }
            } else {
                // The read belongs to this row alone: on the group it would start again with each new row.
                ProgressView("Checking accounts…").task { await read() }
            }
        }
    }

    private func read() async {
        do {
            let result = try await api.signIns(assistant)
            try Task.checkCancellation()
            accounts = result.accounts
        } catch { if !Task.isCancelled { problem = error.localizedDescription } }
    }
}

struct AssistantProjectEditor: View {
    let api: ChatAPI
    let assistant: String
    let close: () -> Void
    @State private var root: TAProjectRoot?
    @State private var path = ""
    @State private var indexes: [TAProjectIndexes.Index]?
    @State private var skills: [TAProjectSkills.Skill]?
    @State private var rootError: String?
    @State private var indexError: String?
    @State private var skillError: String?
    @State private var saved = false
    @State private var saving = false
    @State private var revision = 0
    @State private var confirmClose = false
    @State private var confirmReloadRoot = false
    private var dirty: Bool { root != nil && path != (root?.project_dir ?? "") }

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "Project configuration", subtitle: AssistantName.display(assistant)) {
                guard !saving else { return }
                if dirty { confirmClose = true } else { close() }
            } actions: { EmptyView() }
            Divider()
            Form {
                Section("Root folder") {
                    if let root {
                        TextField("Absolute path on the service host", text: $path)
                            .accessibilityIdentifier("project.root")
                            .onChange(of: path) { _, _ in saved = false }
                        if let claimant = root.claimed_by { Text("Also claimed by " + claimant).foregroundStyle(.secondary) }
                        if ["missing", "invalid"].contains(root.state) {
                            Text("The stored folder is " + root.state + ".").foregroundStyle(.secondary)
                        }
                        HStack {
                            Button("Save root folder") { Task { await save() } }
                                .disabled(!dirty || !path.hasPrefix("/") || saving)
                            if saved { Text("Saved").foregroundStyle(.secondary) }
                        }
                    } else if rootError == nil { ProgressView("Loading root folder…") }
                    if let rootError {
                        Text(rootError).foregroundStyle(.secondary)
                        Button("Reload root folder") {
                            if dirty { confirmReloadRoot = true }
                            else { Task { await loadRoot() } }
                        }
                        if confirmReloadRoot {
                            Text("Discard the edited path and reload?")
                            Button("Discard and reload", role: .destructive) { confirmReloadRoot = false; Task { await loadRoot() } }
                            Button("Keep editing") { confirmReloadRoot = false }
                        }
                    }
                }
                Section("Search indexes") {
                    if let indexes {
                        if indexes.isEmpty { Text("No indexes for this folder").foregroundStyle(.secondary) }
                        ForEach(indexes, id: \.index_id) { item in
                            LabeledContent {
                                Text(item.pinned ? item.state.capitalized + " · Pinned" : item.state.capitalized)
                            } label: {
                                Text(item.index_id)
                                Text(item.root_path)
                            }
                        }
                    } else if let indexError {
                        Text(indexError).foregroundStyle(.secondary)
                        Button("Retry indexes") { Task { await loadIndexes() } }
                    } else { ProgressView("Loading indexes…") }
                }
                Section("Project skills") {
                    if let skills {
                        if skills.isEmpty { Text("No project skills").foregroundStyle(.secondary) }
                        ForEach(skills, id: \.path) { item in
                            VStack(alignment: .leading) {
                                Text(item.name)
                                if let detail = item.description { Text(detail).font(.callout) }
                                Text(item.path).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                    } else if let skillError {
                        Text(skillError).foregroundStyle(.secondary)
                        Button("Retry skills") { Task { await loadSkills() } }
                    } else { ProgressView("Loading skills…") }
                }
            }
            .formStyle(.grouped).scrollContentBackground(.hidden)
            .disabled(saving)
        }
        .background(Foundry.canvas).foregroundStyle(Foundry.text).tint(Foundry.accent)
        #if os(macOS)
        .frame(minWidth: 480, minHeight: 440)
        #endif
        .workspaceDecision("Discard the edited folder path?", active: confirmClose) {
            Button("Discard", role: .destructive, action: close)
            Button("Keep editing") { confirmClose = false }
        }
        .task { await loadRoot() }
        .task(id: revision) { await loadIndexes() }
        .task(id: revision) { await loadSkills() }
    }

    private func loadRoot() async {
        do {
            let result = try await api.projectRoot(assistant)
            try Task.checkCancellation()
            root = result
            path = result.project_dir ?? ""
            rootError = nil
        } catch { if !Task.isCancelled { rootError = error.localizedDescription } }
    }

    private func loadIndexes() async {
        do {
            let result = try await api.projectIndexes(assistant)
            try Task.checkCancellation()
            indexes = result.indexes
            indexError = nil
        } catch { if !Task.isCancelled { indexes = nil; indexError = error.localizedDescription } }
    }

    private func loadSkills() async {
        do {
            let result = try await api.projectSkills(assistant)
            try Task.checkCancellation()
            skills = result.skills
            skillError = nil
        } catch { if !Task.isCancelled { skills = nil; skillError = error.localizedDescription } }
    }

    private func save() async {
        guard let root, !saving else { return }
        saving = true
        defer { saving = false }
        do {
            let result = try await api.setProjectRoot(root, path: path)
            self.root = result
            path = result.project_dir ?? ""
            rootError = nil
            saved = true
            skills = nil; indexes = nil
            revision += 1
        } catch { rootError = error.localizedDescription }
    }
}
