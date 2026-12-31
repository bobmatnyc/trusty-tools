import SwiftUI

/// Why: the app is a device of its own, and the user must know what that allows before Touch ID.
/// What: what pairing allows, where the code comes from, the field for it, the address to check, the characters to compare, and
/// how to take the pairing back. Without Touch ID a sentence stands in the place of the field.
/// Test: `ConversationStateTests`, `ConversationPictureTests`
struct ConversationPairing: View {
    let state: ConversationState
    let isPicture: Bool
    let colors: ConversationColors
    let act: @MainActor (ConversationAction) -> Void
    @State private var code = ""

    var body: some View {
        Text(ConversationTexts.pairingTitle).font(.headline).accessibilityAddTraits(.isHeader)
        line(ConversationTexts.pairingAllows)
        if !state.canUseTouchID {
            Label(ConversationTexts.noTouchID, systemImage: "exclamationmark.triangle.fill")
                .foregroundStyle(colors.warning.color)
                .fixedSize(horizontal: false, vertical: true)
        }
        step
        line(ConversationTexts.revoke).font(.callout).foregroundStyle(colors.quiet.color)
    }

    @ViewBuilder private var step: some View {
        switch state.pairing {
        case .enterCode:
            if state.buttons.contains(.useCode) {
                line(ConversationTexts.codeSource)
                HStack(spacing: 10) {
                    field
                    ConversationKey(button: .useCode, fill: colors.start, colors: colors, action: useCode)
                        .disabled(trimmed.isEmpty && !isPicture)
                }
                line(ConversationTexts.touchIDNext)
            }
        case .confirm(let address):
            line(ConversationTexts.confirm(address))
            keys
        case .approval(let fingerprint):
            line(ConversationTexts.approval(fingerprint))
            keys
        }
    }

    private var keys: some View {
        HStack(spacing: 10) {
            if state.buttons.contains(.pair) {
                ConversationKey(button: .pair, fill: colors.start, colors: colors) { act(.pair) }
            }
            if state.buttons.contains(.cancelPairing) {
                ConversationKey(button: .cancelPairing, colors: colors) { act(.cancelPairing) }
            }
        }
    }

    @ViewBuilder private var field: some View {
        let shape = RoundedRectangle(cornerRadius: 6)
        Group {
            if isPicture {
                Text(ConversationTexts.codeLabel).frame(maxWidth: .infinity, alignment: .leading)
            } else {
                TextField(ConversationTexts.codeLabel, text: $code,
                          prompt: Text(ConversationTexts.codeLabel).foregroundStyle(colors.quiet.color))
                    .textFieldStyle(.plain)
                    .autocorrectionDisabled()
                    .onSubmit(useCode)
            }
        }
        .padding(7)
        .overlay { shape.strokeBorder(colors.quiet.color) }
    }

    private var trimmed: String { code.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// The code works once, so it does not stay in the field.
    private func useCode() {
        let code = trimmed
        guard !code.isEmpty else { return }
        self.code = ""
        act(.useCode(code))
    }

    private func line(_ text: String) -> some View { Text(text).fixedSize(horizontal: false, vertical: true) }
}
