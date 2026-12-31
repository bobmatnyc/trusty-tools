import Accessibility
import SwiftUI

/// Why: the user speaks with the assistant and hears Marin, and always sees whether the microphone is open.
/// What: draws one `ConversationState` and hands every button to `act`. The state and Stop are above the part that scrolls.
/// Start stands below the lines on where the texts go, so nobody reaches it without them.
/// Test: `ConversationStateTests`, `ConversationPictureTests`; VoiceOver by hand on a Mac.
public struct ConversationView: View {
    private let state: ConversationState
    /// A picture cannot hold a scroll view, a text field or a text that can be selected.
    private let isPicture: Bool
    private let act: @MainActor (ConversationAction) -> Void
    @Environment(\.colorScheme) private var scheme
    @State private var asksToRemove = false

    public init(state: ConversationState, act: @escaping @MainActor (ConversationAction) -> Void) {
        self.init(state: state, isPicture: false, act: act)
    }

    init(state: ConversationState, isPicture: Bool, act: @escaping @MainActor (ConversationAction) -> Void) {
        self.state = state
        self.isPicture = isPicture
        self.act = act
    }

    private var colors: ConversationColors { .of(scheme) }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            head
            if let notice = state.notice {
                Label(notice, systemImage: "exclamationmark.circle")
                    .foregroundStyle(colors.warning.color)
                    .fixedSize(horizontal: false, vertical: true)
            }
            switch state.page {
            case .pairing:
                ConversationPage(isPicture: isPicture) {
                    ConversationPairing(state: state, isPicture: isPicture, colors: colors, act: act)
                }
            case .link:
                ConversationPage(isPicture: isPicture) {
                    keys(of: state.buttons)
                    lastTurns
                    revoke
                }
            case .beforeStart: ConversationPage(isPicture: isPicture) { beforeStart }
            case .running: ConversationPage(isPicture: isPicture, followsEnd: true) { running }
            }
            if let line = state.costLine { Text(line).font(.callout).foregroundStyle(colors.quiet.color) }
        }
        .foregroundStyle(colors.text.color)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onChange(of: state.phase) {
            if let words = state.announcement { AccessibilityNotification.Announcement(words).post() }
        }
    }

    // MARK: The head, which never scrolls

    private var head: some View {
        HStack(alignment: .top, spacing: 12) {
            if state.buttons.contains(.stop) {
                ConversationKey(button: .stop, fill: colors.stop, colors: colors) { act(.stop) }
                    .disabled(!state.isStopEnabled)
            }
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: state.symbol).font(.title2).frame(width: 30)
                VStack(alignment: .leading, spacing: 2) {
                    Text(state.title).font(.title2.weight(.semibold)).fixedSize(horizontal: false, vertical: true)
                    // Not beside the title: next to the list of the modes the smallest page is too narrow for both.
                    microphone
                    if let detail = state.detail {
                        Text(detail).fixedSize(horizontal: false, vertical: true)
                    }
                }
                Spacer(minLength: 0)
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(state.spokenState)
            .accessibilityAddTraits(.updatesFrequently)
        }
    }

    private var microphone: some View {
        HStack(spacing: 8) {
            if state.isMicrophoneOpen { ConversationMeter(full: state.fullBars, color: colors.live.color) }
            Label(state.microphoneWords, systemImage: state.microphoneSymbol)
                .fontWeight(state.isMicrophoneOpen ? .semibold : .regular)
        }
        .foregroundStyle(state.isMicrophoneOpen ? colors.live.color : colors.quiet.color)
        .fixedSize()
    }

    // MARK: The pages

    @ViewBuilder private var beforeStart: some View {
        Text(ConversationTexts.beforeTitle).font(.headline).accessibilityAddTraits(.isHeader)
        ForEach(state.linesBeforeStart, id: \.self) { line in
            ConversationPoint(text: Text(line))
        }
        keys(of: state.buttons.filter { $0 != .removePairing })
        lastTurns
        keys(of: state.buttons.filter { $0 == .removePairing })
        revoke
    }

    /// One below the other: beside each other they are too wide for the smallest page.
    private func keys(of buttons: [ConversationButton]) -> some View {
        ForEach(buttons, id: \.self) { button in
            switch button {
            case .start, .tryAgain: ConversationKey(button: button, fill: colors.start, colors: colors) { act(.start) }
            case .unlock: ConversationKey(button: button, fill: colors.start, colors: colors) { act(.unlock) }
            case .headphones:
                ConversationKey(button: button, colors: colors) { act(.startWithHeadphones) }.help(ConversationTexts.headphonesHelp)
            case .noInterruption: ConversationKey(button: button, colors: colors) { act(.startWithoutInterruption) }
            case .cancelPairing: ConversationKey(button: button, colors: colors) { act(.cancelPairing) }
            case .removePairing:
                ConversationKey(button: button, colors: colors) { asksToRemove = true }
                    .confirmationDialog(ConversationTexts.removeTitle, isPresented: $asksToRemove) {
                        Button("Remove Pairing", role: .destructive) { act(.removePairing) }
                    } message: { Text(PairingText.revoke) }
            case .stop, .useCode, .pair: EmptyView()
            }
        }
    }

    @ViewBuilder private var lastTurns: some View {
        if !state.turns.isEmpty {
            Text(ConversationTexts.lastTitle).font(.headline).accessibilityAddTraits(.isHeader)
            Text(ConversationTexts.lastNote).font(.callout).foregroundStyle(colors.quiet.color)
                .fixedSize(horizontal: false, vertical: true)
            turns
        }
    }

    private var revoke: some View {
        Text(ConversationTexts.revoke).font(.callout).foregroundStyle(colors.quiet.color)
            .fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private var running: some View {
        if state.turns.isEmpty, state.heard.isEmpty { Text(ConversationTexts.noTurns).foregroundStyle(colors.quiet.color) }
        turns
        if !state.heard.isEmpty {
            Text(state.heard).font(.title3).italic().foregroundStyle(colors.quiet.color)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityLabel("You, not finished: \(state.heard)")
        }
    }

    private var turns: some View {
        ForEach(state.turns) { turn in
            VStack(alignment: .leading, spacing: 2) {
                Text(turn.name).font(.callout.weight(.semibold)).foregroundStyle(colors.quiet.color)
                words(turn.text)
                if let line = turn.line {
                    Label(line, systemImage: turn.markSymbol).font(.callout).foregroundStyle(colors.warning.color)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(turn.spoken)
        }
    }

    @ViewBuilder private func words(_ text: String) -> some View {
        let words = Text(text).font(.title3).fixedSize(horizontal: false, vertical: true)
        if isPicture { words } else { words.textSelection(.enabled) }
    }
}

/// One point of a list. It has as many lines as it needs.
struct ConversationPoint: View {
    let text: Text

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text("•").accessibilityHidden(true)
            text.fixedSize(horizontal: false, vertical: true)
        }
    }
}

/// The part below the head. A long answer scrolls, and a running conversation stays at its end.
private struct ConversationPage<Content: View>: View {
    let isPicture: Bool
    var followsEnd = false
    @ViewBuilder let content: Content

    var body: some View {
        if isPicture {
            // As much as the window shows, without a scroll view.
            Color.clear.overlay(alignment: .topLeading) { stack.fixedSize(horizontal: false, vertical: true) }.clipped()
        } else {
            ScrollView { stack }
                .defaultScrollAnchor(followsEnd ? .bottom : .top, for: .initialOffset)
                .defaultScrollAnchor(followsEnd ? .bottom : .top, for: .sizeChanges)
                .scrollBounceBehavior(.basedOnSize)
        }
    }

    private var stack: some View {
        VStack(alignment: .leading, spacing: 10) { content }.frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// The loudness as a number of full bars; an empty bar is only an outline. With Reduce Motion a bar changes at once.
private struct ConversationMeter: View {
    let full: Int
    let color: Color
    @Environment(\.accessibilityReduceMotion) private var isCalm

    var body: some View {
        HStack(alignment: .bottom, spacing: 3) {
            ForEach(0..<ConversationState.meterBars, id: \.self) { bar in
                RoundedRectangle(cornerRadius: 1.5)
                    .fill(color.opacity(bar < full ? 1 : 0))
                    .strokeBorder(color, lineWidth: 1)
                    .frame(width: 5, height: 6 + CGFloat(bar) * 3)
            }
        }
        .animation(isCalm ? nil : .linear(duration: 0.1), value: full)
    }
}

/// One button with measured colours. Without a fill it has an outline.
struct ConversationKey: View {
    let button: ConversationButton
    var fill: Ink?
    let colors: ConversationColors
    let action: @MainActor () -> Void

    var body: some View {
        Button(action: action) {
            if let symbol = button.symbol { Label(button.title, systemImage: symbol) } else { Text(button.title) }
        }
        .buttonStyle(ConversationKeyStyle(fill: fill, colors: colors))
    }
}

private struct ConversationKeyStyle: ButtonStyle {
    let fill: Ink?
    let colors: ConversationColors
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: 8)
        configuration.label
            .fontWeight(.semibold)
            .foregroundStyle(fill == nil ? colors.text.color : colors.onButton.color)
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
            .background {
                if let fill { shape.fill((isEnabled ? fill : colors.off).color) } else { shape.strokeBorder(colors.quiet.color) }
            }
            .contentShape(shape)
            // Pressed shows as a smaller key, because less colour would be less contrast.
            .scaleEffect(configuration.isPressed ? 0.97 : 1)
            .fixedSize()
    }
}
