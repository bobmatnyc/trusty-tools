#if os(macOS)
import SwiftUI

/// The signed-in user beside the gear. Without a known name it is a neutral person symbol.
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

/// #14212: the avatar only shows who is signed in; the gear is the one button that opens settings.
struct SettingsGear: View {
    let avatar: UserAvatar
    let open: () -> Void

    var body: some View {
        HStack(spacing: 8) {
            ZStack {
                Circle().fill(Foundry.accent)
                if avatar.initials.isEmpty {
                    Image(systemName: "person.fill").font(.system(size: 12, weight: .semibold))
                } else {
                    Text(avatar.initials).font(.system(size: 11, weight: .semibold)).lineLimit(1)
                }
            }
            .foregroundStyle(Foundry.inverse).frame(width: 26, height: 26)
            .help(avatar.label)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(avatar.label).accessibilityAddTraits(.isImage)
            .accessibilityIdentifier("desktop.avatar")
            Button(action: open) {
                Image(systemName: "gearshape").font(.system(size: 16, weight: .medium))
                    .frame(width: 28, height: 28).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Settings").accessibilityIdentifier("desktop.settings")
            .help("Settings (⌘,)")
        }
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
