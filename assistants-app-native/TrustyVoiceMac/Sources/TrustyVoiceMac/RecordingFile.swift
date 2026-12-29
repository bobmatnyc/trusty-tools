import AppKit
import FileTranscript
import Observation
import UniformTypeIdentifiers
import VoiceMacCore

/// Why: a sound file is chosen in the same way from the menu, the pane and Full.
/// What: the file panel and the model of the one opened file. It tells the file work when dictation uses Apple's
/// recognition. A change between Mini and Full changes nothing here.
/// Test: physical, checks A1 to A8 of the checks page; its rules in `FileTranscriptModelTests`.
@MainActor final class RecordingFile {
    private let app: DictationController
    let model: FileTranscriptModel
    private let presence: Presence
    private var panel: NSOpenPanel?

    init(app: DictationController, presence: Presence) {
        self.app = app
        self.presence = presence
        model = FileTranscriptModel { text, done in app.copy(text, done: done) }
        follow()
    }

    private func follow() {
        withObservationTracking { model.dictation(usesApple: app.usesAppleSpeech) } onChange: { [weak self] in
            Task { @MainActor in self?.follow() }
        }
    }

    /// The panel is not modal, so the shortcut of dictation goes on working.
    func choose() {
        app.isChoosingFile = true
        presence.update()
        NSApplication.shared.activate()
        if let panel { return panel.makeKeyAndOrderFront(nil) }
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.audio]
        panel.message = "Choose a recording. It is only read, and it stays on this Mac."
        self.panel = panel
        panel.begin { [weak self] answer in
            guard let self else { return }
            let file = answer == .OK ? panel.url : nil
            self.panel = nil
            if let file {
                model.open(file)
                app.show(.file)
            } else if !app.isFullOpen {
                // With Mini the app before gets the keyboard back. With Full open this would hide Full.
                NSApplication.shared.hide(nil)
            }
            // `FullWindow` sees this change.
            app.isChoosingFile = false
        }
    }
}
