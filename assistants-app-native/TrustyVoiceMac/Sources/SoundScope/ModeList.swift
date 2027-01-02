import SwiftUI
import VoiceMacCore

/// Why: each mode of Full is one click away, with its name, and the shown one is seen at once.
/// What: a sidebar that is always there: a row for each mode, and the heading "Beta" above the last two. The arrow keys go through it, and
/// VoiceOver finds it as "Navigation". The chosen row differs by its shape and its weight too, not by its colour alone. A line in
/// the row shows the keyboard focus, also when Tab goes through the rows. The first click from another app chooses a mode. The letters
/// follow the sidebar size in the settings of macOS and the text size.
/// Test: `FullPictureTests`, `FullLayoutTests`, `oneRowShowsTheFocus`; the keys, the first click and VoiceOver by hand on a Mac.
package struct ModeList: View {
    let section: FullSection
    let choose: @MainActor (FullSection) -> Void
    @Environment(\.colorScheme) private var scheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.appearsActive) private var isActive
    @Environment(\.sidebarRowSize) private var rowSize
    @Environment(\.dynamicTypeSize) private var textSize
    /// The list itself, for the arrow keys.
    @FocusState private var isFocused: Bool
    /// With "Keyboard navigation" in the settings of macOS, Tab goes to each row.
    @FocusState private var focusedRow: FullSection?

    package init(section: FullSection, choose: @escaping @MainActor (FullSection) -> Void) {
        self.section = section
        self.choose = choose
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: FullLayout.listGap) {
            ForEach(FullSection.finished, id: \.self) { row($0) }
            Text(FullSection.betaName)
                .font(.system(size: FullLayout.smallText(text: text), weight: .semibold))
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
        // The rows show it. This also takes the ring of macOS away from them.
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

    /// Whether `mode` has the line of the focus. Without a row of its own the focus is at the chosen one.
    package static func showsFocus(_ mode: FullSection, chosen: FullSection, focusedRow: FullSection?, isListFocused: Bool) -> Bool {
        if let focusedRow { mode == focusedRow } else { isListFocused && mode == chosen }
    }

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
                if Self.showsFocus(mode, chosen: section, focusedRow: focusedRow, isListFocused: isFocused) {
                    shape.inset(by: 2).strokeBorder(Color(words), lineWidth: 2)
                }
            }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .focused($focusedRow, equals: mode)
        // While the user dictates into another app, Full is not the active window, and the first click must do it.
        .allowsWindowActivationEvents()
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
