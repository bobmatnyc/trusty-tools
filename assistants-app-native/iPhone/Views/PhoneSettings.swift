import SwiftUI

/// Everything the gear opens on the iPhone and iPad (#14212).
///
/// Why: the paired phone may read a few settings and change none on the Mac, so only those are here.
/// What: three groups by what a setting applies to. It stands as a sheet over the chat, which stays as it is.
/// Test: `PhoneSettingsTests`; pictures from `PhoneSettingsPictureTests`.
struct PhoneSettings: View {
    let store: ChatStore
    /// The one the chat header names.
    let assistant: String?
    let picture: AvatarPicture
    let systemSize: DynamicTypeSize
    @Binding var offset: Int
    let lock: () -> Void
    let close: () -> Void
    @State private var path: [Page]
    /// The OKG Explorer stands over the settings: it has its own ways in two columns, which a page of this stack cannot have.
    @State private var exploring: OKGBrowser?
    @Environment(ShortcutRunner.self) private var shortcuts: ShortcutRunner?
    @AppStorage("deviceBedrockTextOnly") private var deviceBedrockTextOnly = false

    enum Page: Hashable { case picture, profile, shortcuts, signIns(String) }

    init(store: ChatStore, assistant: String?, picture: AvatarPicture, systemSize: DynamicTypeSize, offset: Binding<Int>,
         path: [Page] = [], exploring: OKGBrowser? = nil, lock: @escaping () -> Void, close: @escaping () -> Void) {
        self.store = store
        self.assistant = assistant
        self.picture = picture
        self.systemSize = systemSize
        _offset = offset
        _path = State(initialValue: path)
        _exploring = State(initialValue: exploring)
        self.lock = lock
        self.close = close
    }

    var body: some View {
        ZStack {
            settings.opacity(exploring == nil ? 1 : 0).allowsHitTesting(exploring == nil).accessibilityHidden(exploring != nil)
            if let exploring {
                OKGExplorer(assistants: store.assistants, browser: exploring, back: { self.exploring = nil }, close: close)
            }
        }
        .foregroundStyle(Foundry.text).tint(Foundry.accent)
        .dynamicTypeSize(TextSizing.adjusted(systemSize, by: offset))
    }

    private var settings: some View {
        NavigationStack(path: $path) {
            Form {
                Section(SettingScope.thisMac.label) {
                    NavigationLink(value: Page.picture) {
                        HStack {
                            Text("Your picture")
                            Spacer()
                            AvatarCircle(avatar: store.userAvatar, picture: picture.image).accessibilityHidden(true)
                        }
                    }
                    TextSizeRow(systemSize: systemSize, offset: $offset)
                        .accessibilityIdentifier("phone.textSize")
                    NavigationLink("Shortcuts", value: Page.shortcuts)
                    Button("Lock session", systemImage: "lock") { close(); lock() }
                }
                Section(SettingScope.allAssistants.label) {
                    NavigationLink("Profile", value: Page.profile)
                    LoadedRows(waiting: "Checking connection…", read: { try await store.api.agents() }) { service in
                        LabeledContent("Chat service", value: "Available")
                        if let build = service.label, !build.isEmpty { LabeledContent("Service build", value: build) }
                    }
                }
                if let assistant {
                    Section {
                        Button { exploring = OKGBrowser(api: store.api, assistant: assistant, session: store) } label: {
                            HStack {
                                Text("OKG Explorer")
                                Spacer()
                                Image(systemName: "chevron.forward").font(.footnote.weight(.semibold))
                                    .foregroundStyle(Foundry.secondary).accessibilityHidden(true)
                            }.contentShape(Rectangle())
                        }.buttonStyle(.plain)
                        NavigationLink("Sign-ins", value: Page.signIns(assistant))
                        if assistant == "izzie" {
                            Toggle("Direct Bedrock (text only, no tools)", isOn: $deviceBedrockTextOnly)
                        }
                    } header: { Text(SettingScope.assistant(assistant).label) } footer: {
                        Text("Other settings are changed on your Mac.")
                    }
                }
            }
            .navigationTitle("Settings")
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done", action: close) } }
            .navigationDestination(for: Page.self) { page in
                Group {
                    switch page {
                    case .picture: AvatarPage(avatar: store.userAvatar, picture: picture)
                    case .profile: ProfilePage(store: store)
                    case .shortcuts: if let shortcuts { ShortcutSettings(runner: shortcuts) }
                    case .signIns(let assistant):
                        Form {
                            Section { AssistantSignIns(api: store.api, assistant: assistant) } header: {
                                Text(SettingScope.assistant(assistant).label)
                            } footer: { Text("Sign in to an account on your Mac.") }
                        }.navigationTitle("Sign-ins")
                    }
                }.modifier(SettingsSurface())
            }
            .modifier(SettingsSurface())
        }
    }
}

/// Stands above a sheet that covers the message box and its microphone sign.
struct MicrophoneRow: View {
    let voiceChat: PhoneVoiceChat

    var body: some View {
        if voiceChat.microphoneOn {
            HStack {
                Label("Microphone is on", systemImage: "mic.fill").accessibilityElement(children: .combine)
                Spacer()
                Button { voiceChat.stopListening() } label: { Text("Stop").frame(minWidth: 44, minHeight: 44).contentShape(Rectangle()) }
                    .accessibilityLabel("Stop listening").accessibilityIdentifier("phone.stopListening")
            }
            .padding(.horizontal, 18).padding(.vertical, 4).background(Foundry.raised)
            .dynamicTypeSize(...DynamicTypeSize.accessibility1) // As the header: it takes room from every page.
        }
    }
}

struct SettingsSurface: ViewModifier {
    func body(content: Content) -> some View {
        content.scrollContentBackground(.hidden).background(Foundry.canvas).navigationBarTitleDisplayMode(.inline)
    }
}

private struct ProfilePage: View {
    let store: ChatStore

    var body: some View {
        Form {
            Section {
                LoadedRows(waiting: "Loading profile…", read: {
                    let profile = try await store.api.readProfile()
                    store.userName = profile.name // The initials beside the gear follow.
                    return profile
                }) { profile in
                    ForEach(TAProfile.Field.allCases, id: \.self) { field in
                        let value = profile.fields[field] ?? ""
                        LabeledContent(field.title, value: value.isEmpty ? "Not set" : value)
                    }
                }
            } header: { Text(SettingScope.allAssistants.label) } footer: { Text("Change your profile on your Mac.") }
        }.navigationTitle("Profile")
    }
}

/// Rows that need one read: a wait, the rows, or the reason and a retry. A failed read shows no older value.
private struct LoadedRows<Value, Rows: View>: View {
    let waiting: String
    let read: @MainActor () async throws -> Value
    @ViewBuilder let rows: (Value) -> Rows
    @State private var value: Value?
    @State private var problem: String?

    var body: some View {
        if let value { rows(value) }
        else if let problem {
            Text(problem).foregroundStyle(Foundry.secondary)
            Button("Try again") { self.problem = nil }
        } else {
            // The read belongs to this row alone: on a group it would start again with each new row.
            ProgressView(waiting).task {
                do {
                    let result = try await read()
                    try Task.checkCancellation()
                    value = result
                } catch { if !Task.isCancelled { problem = error.localizedDescription } }
            }
        }
    }
}
