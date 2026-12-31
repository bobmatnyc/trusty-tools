import SwiftUI

/// The signed-in user, rightmost in the toolbar. Without a known name it is a neutral person symbol.
struct UserAvatar: Equatable {
    let name: String

    init(name: String?) { self.name = (name ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }

    /// "River M. Stone" is RS and "lee" is L. Empty when the name is unknown.
    var initials: String {
        let words = name.split(whereSeparator: \.isWhitespace)
        let ends = words.count > 1 ? [words[0], words[words.count - 1]] : Array(words)
        return String(ends.compactMap(\.first)).uppercased()
    }

    var label: String { name.isEmpty ? "Account" : "Signed in as " + name }

    /// What VoiceOver reads for the avatar menu.
    var menuLabel: String { name.isEmpty ? "Account menu" : "Account menu, signed in as " + name }
}

extension ChatStore {
    /// A lock discards the store, so the name never outlives its session.
    var userAvatar: UserAvatar { UserAvatar(name: directoryError == nil ? userName : nil) }

    /// Asks for the profile only while the name is unknown; the account page reports later changes.
    func loadUserName() async {
        guard userName == nil, directoryError == nil, let profile = try? await api.readProfile(),
              !Task.isCancelled else { return }
        userName = profile.name
    }
}

/// Why: #14907 the owner wants assistant names capitalized, while ids name threads, saved
/// selections and service routes.
/// What: display text only. Hyphens and underscores become spaces and each word starts with a
/// capital: "cto-assistant" shows as "Cto Assistant". Never use the result as an id or tag.
/// Test: `SettingsGearTests.testAssistantNamesShowCapitalizedAndIDsStay`.
enum AssistantName {
    static func display(_ id: String) -> String {
        let words = id.split(whereSeparator: { $0 == "-" || $0 == "_" || $0.isWhitespace })
        let shown = words.map { $0.prefix(1).uppercased() + $0.dropFirst() }.joined(separator: " ")
        return shown.isEmpty ? id : shown
    }
}

#if os(macOS)
/// Why: #14907 the avatar is rightmost and its menu holds Settings; the gear is gone.
/// What: a menu labelled with the avatar. It names the signed-in user and opens Settings,
/// as ⌘, does.
/// Test: `SettingsGearTests.testEverySettingHasOneEntryBehindTheAvatar`.
struct AccountMenu: View {
    let avatar: UserAvatar
    let open: () -> Void

    var body: some View {
        Menu {
            Section(avatar.name.isEmpty ? "Account" : avatar.name) {
                Button("Settings…", action: open)
                    .accessibilityLabel("Settings").accessibilityIdentifier("desktop.settings")
            }
        } label: {
            ZStack {
                Circle().fill(Foundry.accent)
                if avatar.initials.isEmpty {
                    Image(systemName: "person.fill").font(.system(size: 12, weight: .semibold))
                } else {
                    Text(avatar.initials).font(.system(size: 11, weight: .semibold)).lineLimit(1)
                }
            }
            .foregroundStyle(Foundry.inverse).frame(width: 26, height: 26)
        }
        .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
        .help(avatar.label + " · Settings (⌘,)")
        .accessibilityLabel(avatar.menuLabel)
        .accessibilityHint("Opens the account menu with Settings")
        .accessibilityIdentifier("desktop.avatar")
    }
}

/// The same stored step as the View menu's text size commands.
struct ConversationTextSize: View {
    @AppStorage("conversationTextStep") private var step = 0

    static func title(_ step: Int) -> String {
        step == 0 ? "Default" : step.formatted(.number.sign(strategy: .always()))
    }

    var body: some View {
        LabeledContent("Conversation text size") {
            HStack {
                Text(Self.title(step)).monospacedDigit().accessibilityHidden(true)
                Stepper("Conversation text size", value: $step, in: DesktopText.steps)
                    .labelsHidden().accessibilityValue(Self.title(step))
                Button("Use default") { step = 0 }.disabled(step == 0)
                    .accessibilityLabel("Use default text size")
            }
        }
    }
}
#endif
