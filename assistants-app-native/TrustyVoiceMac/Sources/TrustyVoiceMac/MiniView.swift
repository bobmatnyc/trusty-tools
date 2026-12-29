import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: the user wants the dictation as a small round instrument that is in nobody's way.
/// What: the state, the time and the wave in the upper half, one large button and five small ones in the lower half.
/// Dragging the face moves the window.
/// Test: by hand on a Mac; `FaceLayoutTests`, `ViewModeTests`.
struct MiniView: View {
    static let foldSeconds = 0.28
    let app: DictationController
    @Environment(\.accessibilityReduceMotion) private var isCalm
    @State private var isVisible = true

    var body: some View {
        ZStack {
            face
            if app.isFaceOpen {
                Group {
                    words.at(FaceLayout.words)
                    Trace(app: app, isRound: true, isVisible: isVisible).at(FaceLayout.trace)
                        .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                        .clipShape(Circle().inset(by: FacePlace.diameter / 2 - FaceLayout.traceRadius))
                }
                .transition(.opacity)
            }
            buttons
        }
        .frame(width: FacePlace.diameter, height: FacePlace.diameter)
        // The shadow of the glass would catch clicks beside the shape.
        .clipShape(FaceShape(openness: app.isFaceOpen ? 1 : 0))
        // A new state in between starts from the present shape.
        .animation(isCalm ? nil : .smooth(duration: Self.foldSeconds), value: app.isFaceOpen)
        // The window of the folded face has only the lower half. Its new size is not a part of the animation: the buttons
        // stay where they are on the screen, also when the size and the state change together.
        .geometryGroup()
        .frame(minHeight: 0, maxHeight: .infinity, alignment: .bottom)
        .environment(\.colorScheme, .dark)
        .onWindowVisibility { isVisible = $0 }
        // This window is never the active one, so each click on it is a first click.
        .allowsWindowActivationEvents()
    }

    private var isRecording: Bool { app.phase == .recording }

    private static let recordingSymbol = Color(red: FaceGlass.recordingSymbol.x, green: FaceGlass.recordingSymbol.y,
                                               blue: FaceGlass.recordingSymbol.z)

    private var words: some View {
        HStack(spacing: 5) {
            Image(systemName: isRecording ? "record.circle.fill" : "waveform")
                .foregroundStyle(isRecording ? Self.recordingSymbol : Color(white: FaceGlass.wordLight))
                .accessibilityHidden(true)
            Text(app.statusWord)
            Elapsed(app: app)
        }
        .foregroundStyle(Color(white: FaceGlass.wordLight))
        .font(.caption.weight(.semibold))
        .shadowOnGlass()
        .fixedSize()
        .allowsHitTesting(false)
    }

    private var face: some View {
        FaceGround(isRecording: isRecording, isOpen: app.isFaceOpen)
            .contentShape(FaceShape(openness: app.isFaceOpen ? 1 : 0))
            .gesture(WindowDragGesture())
    }

    private var buttons: some View {
        ZStack {
            MainControl(app: app, size: FaceLayout.main.width, isOnGlass: true).at(FaceLayout.main)
            ForEach(Array(small.enumerated()), id: \.offset) { index, button in
                let place = FaceLayout.small(index)
                RoundButton(name: button.name, symbol: button.symbol, size: place.width, isOnGlass: true, action: button.action)
                    .disabled(!button.isEnabled)
                    .at(place)
            }
        }
    }

    private struct Small { let name, symbol: String, isEnabled: Bool, action: @MainActor () -> Void }

    /// From left to right along the lower edge.
    private var small: [Small] {
        [.init(name: "Engine: \(app.engine.name)", symbol: "cpu", isEnabled: app.draft == nil) { app.toggleDetails() },
         .init(name: "Shortcut \(app.shortcut.spoken). Change it.", symbol: "keyboard", isEnabled: app.canEditShortcut) { app.editShortcut() },
         app.canCancel
            ? .init(name: "Cancel the dictation", symbol: "xmark", isEnabled: app.draft == nil) { app.cancel() }
            : .init(name: "Close Mini", symbol: "minus", isEnabled: app.phase != .inserting) { app.closeView() },
         .init(name: "Past transcriptions", symbol: "clock", isEnabled: true) { app.toggleHistory() },
         .init(name: "Switch to Full", symbol: "arrow.up.left.and.arrow.down.right", isEnabled: true) { app.switchView(to: .full) }]
    }
}

/// The circle, or its lower half with round corners, and all between.
private struct FaceShape: Shape {
    /// 0 is folded, 1 is the whole circle.
    var openness: Double
    var animatableData: Double {
        get { openness }
        set { openness = newValue }
    }

    func path(in rect: CGRect) -> Path {
        let radius = min(rect.width, rect.height) / 2, part = min(max(openness, 0), 1)
        guard part < 0.999 else { return Path(ellipseIn: rect) }
        func point(_ angle: Double) -> CGPoint { CGPoint(x: rect.midX + cos(angle) * radius, y: rect.midY + sin(angle) * radius) }
        // Where the upper edge meets the circle at the right; angles go down from there.
        let edge = -asin(part), right = point(edge), left = point(.pi - edge)
        let bend = 0.16 * (1 - part), start = edge + bend, end = .pi - edge - bend
        let inset = min(22, (right.x - left.x) / 2)
        var path = Path()
        path.addLines((0...120).map { point(start + (end - start) * Double($0) / 120) })
        path.addQuadCurve(to: CGPoint(x: left.x + inset, y: left.y), control: left)
        path.addLine(to: CGPoint(x: right.x - inset, y: right.y))
        path.addQuadCurve(to: point(start), control: right)
        path.closeSubpath()
        return path
    }
}

/// Why: the whole face is one piece of Liquid Glass, and the desktop shows through it.
/// What: the glass of macOS, a weak dark film, and a thin bright edge. Words, symbols and the wave bring their own shadow.
/// With Increase Contrast the film is strong and the edge white; with Reduce Transparency the face is solid.
/// Test: by hand on a Mac; its numbers in `FaceGlassTests`.
private struct FaceGround: View {
    let isRecording: Bool
    let isOpen: Bool
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var isSolid

    var body: some View {
        let shape = FaceShape(openness: isOpen ? 1 : 0), hasMoreContrast = contrast == .increased
        ZStack {
            if isSolid {
                shape.fill(Color(white: 0.06))
            } else {
                Color.clear.glassEffect(.regular, in: shape)
                shape.fill(.black.opacity(1 - (hasMoreContrast ? FaceGlass.clearnessWithMoreContrast : FaceGlass.clearness)))
            }
            // Inside the shape, because the window ends at its edge.
            shape.stroke(edge(hasMoreContrast), lineWidth: 2 * edgeWidth(hasMoreContrast)).clipShape(shape)
        }
    }

    private func edgeWidth(_ hasMoreContrast: Bool) -> CGFloat {
        if isRecording { return FaceLayout.recordingEdge }
        return hasMoreContrast ? 2 : 1
    }

    private func edge(_ hasMoreContrast: Bool) -> AnyShapeStyle {
        if isRecording { return AnyShapeStyle(Color.red) }
        if hasMoreContrast { return AnyShapeStyle(Color.white) }
        return AnyShapeStyle(LinearGradient(colors: [.white.opacity(0.75), .white.opacity(0.15), .white.opacity(0.45)],
                                            startPoint: .topLeading, endPoint: .bottomTrailing))
    }
}

private extension View {
    /// `place` is measured from the middle of the face.
    func at(_ place: CGRect) -> some View {
        frame(width: place.width, height: place.height).offset(x: place.midX, y: place.midY)
    }

    /// Keeps white words and symbols clear where the desktop behind the glass is white.
    func shadowOnGlass() -> some View {
        shadow(color: .black.opacity(FaceGlass.shadow), radius: FaceGlass.shadowRadii.close)
            .shadow(color: .black.opacity(FaceGlass.shadow), radius: FaceGlass.shadowRadii.soft)
    }
}

/// A round button with a fixed size, so that its place and its click target are certain. It is glass in Full. On the face,
/// which is glass itself, it is a light disc: glass on glass is hard to read.
struct RoundButton: View {
    let name: String
    let symbol: String
    let size: CGFloat
    var tint: Color?
    var isOnGlass = false
    let action: @MainActor () -> Void
    @Environment(\.isEnabled) private var isEnabled

    var body: some View {
        if isOnGlass {
            button.shadowOnGlass().background(tint ?? .white.opacity(FaceGlass.buttonLight), in: .circle)
        } else {
            button.glassEffect(.regular.tint(tint).interactive(isEnabled), in: .circle)
        }
    }

    private var button: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: size * 0.42, weight: .semibold))
                .opacity(isEnabled ? 1 : isOnGlass ? FaceGlass.disabledSymbol : 0.4)
                .frame(width: size, height: size)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .help(name)
        .accessibilityLabel(name)
    }
}

/// Start and Stop of both views.
struct MainControl: View {
    let app: DictationController
    let size: CGFloat
    var isOnGlass = false

    var body: some View {
        switch app.mainButton {
        case .start: RoundButton(name: "Start dictation", symbol: "mic.fill", size: size, isOnGlass: isOnGlass) { app.toggle() }
        case .stop:
            RoundButton(name: "Stop and write", symbol: "stop.fill", size: size, tint: Color(red: 0.8, green: 0.1, blue: 0.12),
                        isOnGlass: isOnGlass) { app.toggle() }
        case .busy:
            RoundButton(name: "\(app.statusWord), please wait", symbol: "hourglass", size: size, isOnGlass: isOnGlass) {}
                .disabled(true)
        }
    }
}
