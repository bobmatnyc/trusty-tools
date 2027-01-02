import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: the user wants the dictation as a small round instrument that is in nobody's way.
/// What: the state, the time and the wave in the upper half, or a kept text with its buttons (`HeldFace`), one large button with the version above it and five small ones in the lower half.
/// Dragging the face moves the window. A right click or Control click opens the menu of the robot (`MiniWindow`), and for
/// VoiceOver each button has the action Show Menu, because this window never has the keyboard.
/// Test: by hand on a Mac; `FaceLayoutTests`, `ViewModeTests`.
struct MiniView: View {
    static let foldSeconds = 0.28
    let app: DictationController
    let menu: NSMenu
    let held: HeldControls
    @Environment(\.accessibilityReduceMotion) private var isCalm
    @Environment(\.colorSchemeContrast) private var contrast
    @State private var isVisible = true
    @State private var anchor = MenuAnchor()

    var body: some View {
        ZStack {
            face
            if app.isFaceOpen {
                Group {
                    if let kept = app.heldWords {
                        HeldFace(words: kept, isReady: held.isReady(app.heldSignals), wasEarly: held.wasEarly, actions: actions)
                    } else {
                        words.at(FaceLayout.words)
                        Trace(app: app, isRound: true, isVisible: isVisible).at(FaceLayout.trace)
                            .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                            .clipShape(Circle().inset(by: FacePlace.diameter / 2 - bandRadius))
                    }
                }
                .transition(.opacity)
            }
            if app.isReadyToDictate { ReadyCaret().at(FaceLayout.ready) }
            VersionMark(.running).at(FaceLayout.version)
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

    /// The wave keeps away from the red edge; the lines after it reach the ring. `Trace` shows the same band.
    private var bandRadius: CGFloat {
        FaceLayout.radius(of: isCalm ? app.calmBand : app.band, hasMoreContrast: contrast == .increased)
    }

    private static let recordingSymbol = Color(red: FaceGlass.recordingSymbol.x, green: FaceGlass.recordingSymbol.y,
                                               blue: FaceGlass.recordingSymbol.z)

    /// `MiniWindow` lets a click through to them only when it counts.
    private var actions: HeldFace.Actions {
        .init(insert: { app.insertHeldText() }, copy: { app.copyHeldTextAndTell() }, discard: { app.dismiss() }, openMenu: { anchor.open(menu) })
    }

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
        FaceGround(isRecording: isRecording, isOpen: app.isFaceOpen, clearness: app.clearness, isReady: app.isReadyToDictate)
            .contentShape(FaceShape(openness: app.isFaceOpen ? 1 : 0))
            .gesture(WindowDragGesture())
    }

    private var buttons: some View {
        ZStack {
            MainControl(app: app, size: FaceLayout.main.width, isOnGlass: true)
                .accessibilityAction(.showMenu) { anchor.open(menu) }
                .background(MenuPlace(anchor: anchor))
                .at(FaceLayout.main)
            ForEach(Array(small.enumerated()), id: \.offset) { index, button in
                let place = FaceLayout.small(index)
                RoundButton(name: button.name, symbol: button.symbol, size: place.width, isOnGlass: true, action: button.action)
                    .disabled(!button.isEnabled)
                    .accessibilityAction(.showMenu) { anchor.open(menu) }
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

private extension View {
    /// `place` is measured from the middle of the face.
    func at(_ place: CGRect) -> some View {
        frame(width: place.width, height: place.height).offset(x: place.midX, y: place.midY)
    }
}

extension View {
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
            RoundButton(name: "\(app.statusWord), please wait", symbol: app.busySymbol, size: size, isOnGlass: isOnGlass) {}
                .disabled(true)
        }
    }
}
