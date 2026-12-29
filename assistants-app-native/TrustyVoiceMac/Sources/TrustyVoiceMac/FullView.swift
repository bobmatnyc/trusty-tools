import FileTranscript
import SwiftUI
import VoiceMacCore

/// Why: some work needs room: a longer text to read, a sound file with its speakers, the lists of past texts and of own words.
/// What: five parts, chosen in the toolbar, which macOS draws in glass. Above them, in every part, is the running
/// dictation. Texts have a plain background.
/// Test: by hand on a Mac; its rules in `ViewModeTests`.
struct FullView: View {
    let app: DictationController
    let file: FileTranscriptModel
    let beta: BetaTesters
    let openRecording: @MainActor () -> Void
    let openSettings: @MainActor (SystemPermissions.Page) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 10) {
                session
                SessionNotes(app: app, openSettings: openSettings)
            }
            .buttonStyle(.glass)
            .padding(16)
            Divider()
            part.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        // Room for the title and all parts in the toolbar.
        .frame(minWidth: 720, minHeight: 520)
        .toolbar {
            ToolbarItem(placement: .principal) {
                Picker("Part", selection: Binding(get: { app.section }, set: { app.choose($0) })) {
                    ForEach(FullSection.allCases, id: \.self) { Text($0.name).tag($0) }
                }
                .pickerStyle(.segmented)
            }
            // Beside the window buttons.
            ToolbarItem(placement: .navigation) { TinyMini(isRecording: app.phase == .recording) { app.switchView(to: .mini) } }
            // The circle is glass itself.
            .sharedBackgroundVisibility(.hidden)
        }
    }

    private var session: some View {
        HStack(spacing: 14) {
            GlassEffectContainer {
                HStack(spacing: 10) {
                    MainControl(app: app, size: 52)
                    if app.canCancel {
                        RoundButton(name: "Cancel the dictation", symbol: "xmark", size: 36) { app.cancel() }.disabled(app.draft != nil)
                    }
                }
            }
            Trace(app: app, isRound: false)
                .frame(maxWidth: .infinity)
                .frame(height: 72)
            VStack(alignment: .trailing, spacing: 4) {
                Label(app.statusWord, systemImage: app.isMicrophoneOpen ? "record.circle.fill" : "waveform")
                    .foregroundStyle(app.isMicrophoneOpen ? Color.red : Color.primary)
                Elapsed(app: app)
                ShortcutButton(app: app)
            }
            .font(.callout.weight(.semibold))
            .frame(width: 110, alignment: .trailing)
        }
    }

    @ViewBuilder private var part: some View {
        switch app.section {
        case .dictation: typing
        case .file: FileTranscriptView(model: file, choose: openRecording)
        case .history:
            VStack(alignment: .leading, spacing: 10) { HistoryView(app: app, height: nil) }
                .padding(16)
                .background(Color(nsColor: .textBackgroundColor))
        case .words: WordsView(words: app.words)
        case .beta: BetaView(testers: beta)
        }
    }

    private var typing: some View {
        VStack(alignment: .leading, spacing: 10) {
            EngineView(app: app)
            Divider()
            if let entry = app.history.entries.first {
                HStack {
                    Text("Last text").font(.headline)
                    Text(entry.detail).font(.caption).monospacedDigit().foregroundStyle(.secondary)
                    Spacer()
                    Button(app.copiedID == entry.id ? "Copied" : "Copy") { app.copyPastText(entry.id) }
                }
                ScrollView {
                    Text(entry.text).font(.title3).lineSpacing(4).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            } else {
                Text("Click into a text field of another app, press \(app.shortcut.spoken) and speak. The text goes into that field and is shown here too.")
                    .foregroundStyle(.secondary)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .textBackgroundColor))
    }
}

/// The way to Mini: a small picture of it, a glass circle with the wave in its upper half. No microphone, because this
/// button starts nothing.
private struct TinyMini: View {
    let isRecording: Bool
    let action: @MainActor () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "waveform")
                .font(.system(size: 13, weight: .semibold))
                .offset(y: -5)
                .frame(width: 32, height: 32)
                .contentShape(.circle)
        }
        .buttonStyle(.plain)
        .glassEffect(.regular.interactive(), in: .circle)
        .overlay {
            if isRecording { Circle().strokeBorder(.red, lineWidth: 3).allowsHitTesting(false) }
        }
        // While the user dictates into another app, Full is not the active window, and the first click must do it.
        .allowsWindowActivationEvents()
        .help("Switch to Mini")
        .accessibilityLabel("Switch to Mini")
    }
}
