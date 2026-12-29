import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: Mini is not on the screen while Full is open, but the user must see what the slider does.
/// What: how clear the glass of Mini is, with a small folded and a small recording face over a light and a dark ground. Both
/// are drawn by `FaceGround`, as Mini is. Closed at first, so that the last text keeps its room.
/// Test: by hand on a Mac; its rules in `FaceClearnessTests`, its room in `FullLayoutTests`.
struct AppearanceView: View {
    let app: DictationController
    @State private var isOpen = false
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var isSolid

    var body: some View {
        DisclosureGroup("Appearance", isExpanded: $isOpen) {
            HStack(spacing: 16) {
                sample
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text("Glass of Mini: \(app.clearnessWords) clear").monospacedDigit().accessibilityHidden(true)
                        Spacer()
                        Button("Reset") { app.resetClearness() }
                            .disabled(app.isClearnessDefault)
                            .help("Back to \(Int(FaceGlass.clearness * 100)) percent")
                            .accessibilityLabel("Reset how clear Mini is")
                    }
                    HStack {
                        Text("Darker").accessibilityHidden(true)
                        Slider(value: Binding(get: { app.clearness }, set: { app.chooseClearness($0) }), in: FaceGlass.clearnessRange) {
                            Text("How clear Mini is")
                        }
                        .labelsHidden()
                        .accessibilityValue(app.clearnessWords)
                        Text("Clearer").accessibilityHidden(true)
                    }
                    if let line = FaceGlass.overrideLine(isSolid: isSolid, hasMoreContrast: contrast == .increased) {
                        Text(line).foregroundStyle(.secondary)
                    }
                }
                .font(.callout)
            }
            .frame(height: FullLayout.appearanceHeight)
        }
    }

    private var sample: some View {
        HStack(spacing: 12) {
            face(isRecording: false)
            face(isRecording: true)
        }
        .padding(.horizontal, 10)
        .frame(maxHeight: .infinity)
        .background {
            // Lines like those of a text, once dark on light and once light on dark.
            HStack(spacing: 0) {
                ForEach([false, true], id: \.self) { isDark in
                    ZStack {
                        Color(white: isDark ? 0.1 : 1)
                        VStack(spacing: 7) {
                            ForEach(0..<8, id: \.self) { _ in Color(white: isDark ? 0.75 : 0.35).frame(height: 3) }
                        }
                        .padding(6)
                    }
                }
            }
        }
        .clipShape(.rect(cornerRadius: 8))
        .environment(\.colorScheme, .dark)
        .accessibilityHidden(true)
    }

    private func face(isRecording: Bool) -> some View {
        let size = FullLayout.sampleFace
        return ZStack {
            FaceGround(isRecording: isRecording, isOpen: isRecording, clearness: app.clearness, scale: size / FacePlace.diameter)
            if isRecording { Image(systemName: "waveform").offset(y: -size / 5) }
            Image(systemName: isRecording ? "stop.fill" : "mic.fill").offset(y: size / 5)
        }
        .font(.system(size: 13, weight: .semibold))
        .foregroundStyle(.white)
        .shadowOnGlass()
        .frame(width: size, height: size)
        // The folded face has only the lower half, and stands in the middle.
        .offset(y: isRecording ? 0 : -size / 4)
    }
}
