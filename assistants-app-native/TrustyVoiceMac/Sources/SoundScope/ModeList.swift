import SwiftUI
import VoiceMacCore

/// Why: each mode of Full is one click away, with its name, and the shown one is seen at once.
/// What: a sidebar that is always there: a row for each mode, and the heading "Beta" above the last two. The arrow keys go through it, and
/// VoiceOver finds it as "Navigation". The chosen row differs by its shape and its weight too, not by its colour alone. The letters
/// follow the sidebar size in the settings of macOS and the text size.
/// Test: `FullPictureTests`, `FullLayoutTests`; the keys and VoiceOver by hand on a Mac.
package struct ModeList: View {
    let section: FullSection
    let choose: @MainActor (FullSection) -> Void
    @Environment(\.colorScheme) private var scheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.appearsActive) private var isActive
    @Environment(\.sidebarRowSize) private var rowSize
    @Environment(\.dynamicTypeSize) private var textSize
    @FocusState private var isFocused: Bool

    package init(section: FullSection, choose: @escaping @MainActor (FullSection) -> Void) {
        self.section = section
        self.choose = choose
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: FullLayout.listGap) {
            ForEach(FullSection.finished, id: \.self) { row($0) }
            Text(FullSection.betaName)
                .font(.system(size: max(text - 2, 11), weight: .semibold))
                .foregroundStyle(Color(colors.quiet))
                .padding(.leading, 10)
                .padding(.bottom, 4)
                .frame(height: FullLayout.headingHeight(text: text), alignment: .bottom)
                .help("To try, not finished")
                .accessibilityLabel("Beta, to try, not finished")
                .accessibilityAddTraits(.isHeader)
            ForEach(FullSection.beta, id: \.self) { row($0) }
        }
        .padding(FullLayout.listEdge)
        .frame(width: FullLayout.listWidth(text: text))
        .frame(maxHeight: .infinity, alignment: .top)
        .background(Color(colors.ground))
        .focusable()
        .focused($isFocused)
        // The chosen row shows it.
        .focusEffectDisabled()
        .onMoveCommand { direction in
            switch direction {
            case .up: choose(section.moved(by: -1))
            case .down: choose(section.moved(by: 1))
            default: break
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Navigation")
    }

    private var colors: ModeColors { .of(scheme, hasMoreContrast: contrast == .increased) }
    private var text: CGFloat { ModeText.points(rowSize, textSize) }

    private func row(_ mode: FullSection) -> some View {
        let isChosen = mode == section, shape = RoundedRectangle(cornerRadius: 7)
        let words = isChosen ? (isActive ? colors.chosenText : colors.inactiveText) : colors.text
        return Button {
            isFocused = true
            choose(mode)
        } label: {
            HStack(spacing: 8) {
                Image(systemName: mode.symbol).frame(width: text * 1.6).accessibilityHidden(true)
                Text(mode.name).lineLimit(1).fixedSize()
                Spacer(minLength: 0)
            }
            .font(.system(size: text, weight: isChosen ? .semibold : .regular))
            .foregroundStyle(Color(words))
            .padding(.leading, 10)
            .frame(height: FullLayout.rowHeight(text: text))
            .background {
                if isChosen { shape.fill(Color(isActive ? colors.chosen : colors.inactive)) }
            }
            .overlay {
                if isChosen, isFocused { shape.inset(by: 2).strokeBorder(Color(words), lineWidth: 1) }
            }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .help("\(mode.name) (⌘\(mode.key))")
        .accessibilityLabel(mode.name)
        .accessibilityAddTraits(isChosen ? .isSelected : [])
    }
}

/// The letters of the list in points: the larger one of the two settings.
/// Test: `aLargerTextSizeGivesLargerLetters`
package enum ModeText {
    package static func points(_ rows: SidebarRowSize, _ size: DynamicTypeSize) -> CGFloat {
        let row: CGFloat = switch rows {
        case .small: 11
        case .large: 15
        default: 13
        }
        let scaled: CGFloat = switch size {
        case .xLarge: 15
        case .xxLarge: 17
        case .xxxLarge: 19
        case let size where size.isAccessibilitySize: 22
        default: 0
        }
        return max(row, scaled)
    }
}
