import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: Mini and Full show the same sound, and neither knows how it is drawn.
/// What: a dome for the upper half of Mini and a line for Full, both as wide as their place; broken when nothing is
/// recorded. In Mini the colours are always the bright ones, on glass with a shadow. In Full the line lies on the window
/// itself, so its colours follow light and dark mode. While a text is pasted, level lines rise there instead.
/// Test: by hand on a Mac.
struct Trace: View {
    let app: DictationController
    let isRound: Bool
    @Environment(\.accessibilityReduceMotion) private var isCalm

    var body: some View {
        Group {
            if case .pasting(let roll) = isCalm ? app.calmBand : app.band {
                if isRound {
                    PasteBand(roll: roll, form: .dome).environment(\.colorScheme, .dark)
                } else {
                    PasteBand(roll: roll, form: .line)
                }
            } else if isRound {
                ScopeTrace(model: app.scope, isRecording: app.phase == .recording)
                    .environment(\.colorScheme, .dark)
            } else {
                ScopeWave(model: app.scope, isRecording: app.phase == .recording)
            }
        }
        // Dragging the face goes through it.
        .allowsHitTesting(false)
        .onChange(of: app.isPasting) {
            if app.announcesPaste(isRound: isRound) { AccessibilityNotification.Announcement("Pasting").post() }
        }
    }
}

/// The time since the start of this recording. It is silent for VoiceOver until the user goes there.
struct Elapsed: View {
    let app: DictationController

    var body: some View {
        if app.phase == .recording {
            TimelineView(.periodic(from: app.recordingStart, by: 1)) { moment in
                let text = elapsedText(moment.date.timeIntervalSince(app.recordingStart))
                Text(text).monospacedDigit().accessibilityLabel("Recording time \(text)")
            }
        }
    }
}
