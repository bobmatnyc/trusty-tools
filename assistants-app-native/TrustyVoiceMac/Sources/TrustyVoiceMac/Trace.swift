import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: Mini and Full show the same sound, and neither knows how it is drawn.
/// What: a dome for the upper half of Mini and a line for Full, both as wide as their place; broken when nothing is
/// recorded. In Mini the colours are always the bright ones, on glass with a shadow. In Full the line lies on the window
/// itself, so its colours follow light and dark mode. From the end of a recording until the text is pasted, level lines turn there as on a tube.
/// The wave and the lines take turns, and in Mini this view goes with the face. So Mini and Full, which stay, watch the window.
/// Test: by hand on a Mac.
struct Trace: View {
    let app: DictationController
    let isRound: Bool
    /// Whether any part of the window can be seen.
    let isVisible: Bool
    @Environment(\.accessibilityReduceMotion) private var isCalm

    var body: some View {
        ZStack {
            let isSeen = isVisible && app.showsBand(isRound: isRound)
            if case .rolling(let roll) = isCalm ? app.calmBand : app.band {
                if isRound {
                    PasteBand(roll: roll, form: .dome, isVisible: isSeen).environment(\.colorScheme, .dark)
                } else {
                    PasteBand(roll: roll, form: .line, isVisible: isSeen)
                }
            } else if isRound {
                ScopeTrace(model: app.scope, isRecording: app.phase == .recording, isVisible: isSeen)
                    .environment(\.colorScheme, .dark)
            } else {
                ScopeWave(model: app.scope, isRecording: app.phase == .recording, isVisible: isSeen)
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
