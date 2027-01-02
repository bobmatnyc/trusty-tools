import SwiftUI
import VoiceMacCore

/// Why: the controls of a kept text come where the paste lines were, so nothing opens elsewhere and Mini does not move.
/// What: a solid plate in the upper half of Mini with the reason, the text and Insert, Copy, Discard, in the colours of
/// `HeldColors` and with no glass. It reads no window state, so an inactive window dims nothing. Where Insert is missing, words
/// say so and the other two stay in their places.
/// Test: `HeldFaceTests`, `HeldPictureTests`
package struct HeldFace: View {
    package struct Actions {
        let insert, copy, discard, openMenu: @MainActor () -> Void

        package init(insert: @escaping @MainActor () -> Void = {}, copy: @escaping @MainActor () -> Void = {},
                     discard: @escaping @MainActor () -> Void = {}, openMenu: @escaping @MainActor () -> Void = {}) {
            self.insert = insert
            self.copy = copy
            self.discard = discard
            self.openMenu = openMenu
        }
    }

    let words: HeldWords
    /// False while the buttons do not take clicks yet.
    let isReady: Bool
    /// A click came too early.
    let wasEarly: Bool
    /// For a file, which cannot hold a scroll view.
    let isPicture: Bool
    let actions: Actions
    @Environment(\.colorSchemeContrast) private var contrast

    package init(words: HeldWords, isReady: Bool, wasEarly: Bool = false, isPicture: Bool = false, actions: Actions = Actions()) {
        self.words = words
        self.isReady = isReady
        self.wasEarly = wasEarly
        self.isPicture = isPicture
        self.actions = actions
    }

    private var hasMoreContrast: Bool { contrast == .increased }
    /// The first line goes on naming the reason; the second one gives way to the answer.
    private var lines: [String] { wasEarly ? [words.lines.first ?? "", HeldWords.earlyLine] : words.lines }

    package var body: some View {
        ZStack {
            HeldPlate().fill(Color(white: HeldColors.plate(hasMoreContrast: hasMoreContrast)))
                // The face below it takes the drag that moves Mini.
                .allowsHitTesting(false)
                .accessibilityHidden(true)
            reason
            text.placed(FaceLayout.heldText)
            buttons
        }
        .foregroundStyle(Color(white: HeldColors.word))
        .frame(width: FacePlace.diameter, height: FacePlace.diameter)
        .accessibilityElement(children: .contain)
        // Before the other buttons of the face.
        .accessibilitySortPriority(1)
    }

    private var reason: some View {
        ZStack {
            HStack(spacing: 4) {
                Image(systemName: "exclamationmark.triangle.fill")
                Text(words.title)
            }
            .font(.system(size: 11, weight: .semibold))
            .fixedSize()
            .placed(FaceLayout.words)
            VStack(spacing: 0) {
                ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                    Text(line).font(.system(size: 11, weight: .medium)).lineLimit(1).minimumScaleFactor(0.85)
                        .frame(height: FaceLayout.heldReason.height / 2)
                }
            }
            .placed(FaceLayout.heldReason)
        }
        .allowsHitTesting(false)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(([words.title + "."] + lines).joined(separator: " "))
        .accessibilityAddTraits(.isHeader)
        .accessibilitySortPriority(5)
    }

    /// Two lines are seen; the rest scrolls, also in a window that is not active.
    private var text: some View {
        Group {
            if let text = words.text {
                if isPicture {
                    lined(text).lineLimit(2).frame(maxHeight: .infinity, alignment: .top)
                } else {
                    ScrollView { lined(text) }.id(text)
                }
            } else {
                Text(HeldWords.hiddenLine).font(.system(size: 12)).multilineTextAlignment(.center)
            }
        }
        .accessibilitySortPriority(4)
    }

    private func lined(_ text: String) -> some View {
        Text(text).font(.system(size: 12)).textSelection(.disabled).frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private var buttons: some View {
        if let missing = words.missingInsert {
            Text("No Insert").font(.system(size: 11, weight: .medium)).foregroundStyle(Color(white: HeldColors.quiet))
                .allowsHitTesting(false)
                .accessibilityLabel(missing.spoken)
                .accessibilitySortPriority(3)
                .placed(FaceLayout.heldButton(0))
        } else {
            button("Insert", 0, actions.insert)
        }
        button("Copy", 1, actions.copy)
        button("Discard", 2, actions.discard)
    }

    private func button(_ name: String, _ index: Int, _ action: @escaping @MainActor () -> Void) -> some View {
        Button(name) { action() }
            .buttonStyle(HeldButton(look: HeldColors.button(isMain: index == 0, isReady: isReady, hasMoreContrast: hasMoreContrast),
                                    isReady: isReady, hasMoreContrast: hasMoreContrast))
            .accessibilityAction(.showMenu) { actions.openMenu() }
            .accessibilitySortPriority(Double(3 - index))
            .placed(FaceLayout.heldButton(index))
    }
}

/// The part of the circle above the middle of the face.
private struct HeldPlate: Shape {
    func path(in rect: CGRect) -> Path {
        let radius = FaceLayout.heldRadius, start = asin(FaceLayout.heldEnd / radius), end = -CGFloat.pi - start
        var path = Path()
        path.addLines((0...90).map { (step: Int) -> CGPoint in
            let angle = start + (end - start) * CGFloat(step) / 90
            return CGPoint(x: rect.midX + cos(angle) * radius, y: rect.midY + sin(angle) * radius)
        })
        path.closeSubpath()
        return path
    }
}

/// It draws all of itself, because macOS may dim its own buttons in a window that is never active.
private struct HeldButton: ButtonStyle {
    let look: HeldColors.Look
    let isReady: Bool
    let hasMoreContrast: Bool

    func makeBody(configuration: Configuration) -> some View {
        let shape = Capsule(), width: CGFloat = configuration.isPressed ? 3 : hasMoreContrast ? 2 : 1
        return configuration.label
            .font(.system(size: 12, weight: .semibold))
            .foregroundStyle(Color(white: look.label))
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(white: look.fill), in: shape)
            .overlay { shape.strokeBorder(Color(white: look.edge), style: StrokeStyle(lineWidth: width, dash: isReady ? [] : [4, 3])) }
            // Insert is as light as its edge, so a press has to be seen inside it.
            .overlay { if configuration.isPressed { shape.inset(by: 4).stroke(Color(white: look.label), lineWidth: 1) } }
            .contentShape(shape)
    }
}

private extension View {
    /// `place` is measured from the middle of the face.
    func placed(_ place: CGRect) -> some View {
        frame(width: place.width, height: place.height).offset(x: place.midX, y: place.midY)
    }
}
