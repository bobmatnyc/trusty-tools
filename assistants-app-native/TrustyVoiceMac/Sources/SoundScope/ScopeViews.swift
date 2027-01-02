import SwiftUI
import VoiceMacCore

/// Why: the upper half of the round Mini shows the voice; the buttons are below it.
/// What: a wave that fills the width and height of its frame and is lower at its ends, as the circle is. Its
/// place is `FaceLayout.trace`; it has a soft shadow under the line, because the face is clear glass.
/// Test: physical, and the pictures of `scope-preview`.
public struct ScopeTrace: View {
    private let model: ScopeModel
    private let isRecording: Bool
    private let isVisible: Bool

    public init(model: ScopeModel, isRecording: Bool, isVisible: Bool) {
        self.model = model
        self.isRecording = isRecording
        self.isVisible = isVisible
    }

    public var body: some View { LiveScope(model: model, isRecording: isRecording, isVisible: isVisible, form: .dome) }
}

/// The same sound as a line from left to right, for the Full window.
public struct ScopeWave: View {
    private let model: ScopeModel
    private let isRecording: Bool
    private let isVisible: Bool

    public init(model: ScopeModel, isRecording: Bool, isVisible: Bool) {
        self.model = model
        self.isRecording = isRecording
        self.isVisible = isVisible
    }

    public var body: some View { LiveScope(model: model, isRecording: isRecording, isVisible: isVisible, form: .line) }
}

/// Why: a picture that nobody sees, or that does not change, must cost nothing.
/// What: at most 30 pictures a second while there is sound in a visible window. Otherwise it draws only when the
/// sound changes, and once more to lie flat. With Reduce Motion it never runs on its own.
private struct LiveScope: View {
    let model: ScopeModel
    let isRecording: Bool
    /// From the view around it, which stays: a watcher of its own would be a new one after each paste.
    let isVisible: Bool
    let form: StandingWave.Form
    @Environment(\.accessibilityReduceMotion) private var isCalm
    /// No frames came for a while, so the wave has run out.
    @State private var isAtRest = true

    var body: some View {
        // A hidden window does not even look at the model, so new sound does not wake it.
        let picture = isRecording && isVisible ? model.picture : SoundPicture()
        Group {
            if isAtRest || isCalm || picture.isSilent {
                ScopeDrawing(picture: isAtRest ? SoundPicture() : picture, form: form, isRecording: isRecording, isCalm: isCalm)
            } else {
                TimelineView(.animation(minimumInterval: 1.0 / 30)) { moment in
                    ScopeDrawing(picture: picture, form: form, isRecording: isRecording, isCalm: isCalm, date: moment.date)
                }
            }
        }
        .task(id: picture.arrival) {
            isAtRest = picture.isSilent
            guard !isAtRest else { return }
            try? await Task.sleep(for: .seconds(picture.restAge))
            // New frames end this task and start the next one.
            if !Task.isCancelled { isAtRest = true }
        }
        // One fixed label: a value would make VoiceOver speak into the recording.
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isImage)
        .accessibilityLabel(isRecording ? "Recording. The wave shows how loud and how bright the sound is." : "Not recording.")
    }
}
