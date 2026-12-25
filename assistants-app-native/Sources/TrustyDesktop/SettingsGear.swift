#if os(macOS)
import SwiftUI

/// What the avatar beside the gear shows. The service has no assistant pictures, so a
/// known assistant shows initials; every other state has its own symbol and spoken label.
enum AssistantAvatar: Equatable {
    case assistant(String), loading, failed, unselected

    init(name: String?, loaded: Bool, failed: Bool) {
        if let name { self = .assistant(name) }
        else if failed { self = .failed }
        else { self = loaded ? .unselected : .loading }
    }

    /// "izzie" is I and "cto-assistant" is CA. Empty when the name has no letter or digit.
    var initials: String {
        guard case .assistant(let name) = self else { return "" }
        let words = name.split { !$0.isLetter && !$0.isNumber }
        return String(words.prefix(2).compactMap(\.first)).uppercased()
    }

    /// Shown when there are no initials.
    var symbol: String {
        switch self {
        case .assistant: "person.fill"
        case .loading: "ellipsis"
        case .failed: "exclamationmark"
        case .unselected: "person.slash"
        }
    }

    var label: String {
        switch self {
        case .assistant(let name): "Assistant: " + name
        case .loading: "Loading assistants"
        case .failed: "Couldn’t load assistants"
        case .unselected: "No assistant selected"
        }
    }
}

/// #14212: the avatar shows whose settings open; the gear is the one button that opens them.
struct SettingsGear: View {
    let avatar: AssistantAvatar
    let open: () -> Void

    var body: some View {
        HStack(spacing: 8) {
            ZStack {
                Circle().fill(Foundry.accent)
                if avatar.initials.isEmpty {
                    Image(systemName: avatar.symbol).font(.system(size: 12, weight: .semibold))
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
