import FileTranscript
import MeetingTester
import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: some work needs room: a longer text to read, a sound file with its speakers, the lists of past texts and of own words.
/// What: five parts, chosen in the toolbar, which macOS draws in glass. Above them, in every part, is the running
/// dictation: the wave from edge to edge, and below it the buttons and the words. Texts have a plain background.
/// Test: by hand on a Mac; its rules in `ViewModeTests` and `FullLayoutTests`.
struct FullView: View {
    let app: DictationController
    let file: FileTranscriptModel
    let beta: BetaTesters
    let menu: NSMenu
    let openRecording: @MainActor () -> Void
    let openSettings: @MainActor (SystemPermissions.Page) -> Void
    @State private var isVisible = true

    var body: some View {
        GeometryReader { window in
            VStack(alignment: .leading, spacing: 0) {
                Trace(app: app, isRound: false, isVisible: isVisible)
                    .frame(maxWidth: .infinity)
                    .frame(height: FullLayout.waveHeight)
                    .padding(.horizontal, FullLayout.waveEdge)
                    .padding(.vertical, FullLayout.gap)
                VStack(alignment: .leading, spacing: 0) {
                    controls
                    messages(window: window.size.height)
                }
                .buttonStyle(.glass)
                .padding(.horizontal, FullLayout.edge)
                .padding(.bottom, FullLayout.bottom)
                Divider()
                part.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
        }
        // Room for the title and all parts in the toolbar.
        .frame(minWidth: 720, minHeight: FullLayout.windowHeight)
        .onWindowVisibility { isVisible = $0 }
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

    /// As high as its content, up to a limit; then it scrolls. Without a message its height is 0.
    /// The notice before a meeting and Stop in it must be whole, so meanwhile a kept text is lower.
    private func messages(window: CGFloat) -> some View {
        let isMeetingFirst = app.section == .beta && beta.shown == .meeting && beta.meeting.needsRoom
        let limit = FullLayout.messagesLimit(window: window, isMeetingFirst: isMeetingFirst,
                                             hasMeetingMessage: beta.meeting.message != nil)
        return ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                // Gives the room above the first message, and only then.
                Color.clear.frame(height: 0)
                SessionNotes(app: app, openSettings: openSettings, textHeight: FullLayout.keptTextHeight(limit: limit))
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(maxHeight: limit, alignment: .top)
        .fixedSize(horizontal: false, vertical: true)
    }

    /// The time is before the word, so it moves nothing when it comes.
    private var controls: some View {
        HStack(spacing: 14) {
            GlassEffectContainer {
                HStack(spacing: 10) {
                    MainControl(app: app, size: FullLayout.controlsHeight)
                    if app.canCancel {
                        RoundButton(name: "Cancel the dictation", symbol: "xmark", size: 36) { app.cancel() }.disabled(app.draft != nil)
                    }
                }
            }
            Spacer()
            Elapsed(app: app)
            Label(app.statusWord, systemImage: app.isMicrophoneOpen ? "record.circle.fill" : "waveform")
                .foregroundStyle(app.isMicrophoneOpen ? Color.red : Color.primary)
            ShortcutButton(app: app)
            MenuButton(menu: menu)
        }
        .font(.callout.weight(.semibold))
        .frame(height: FullLayout.controlsHeight)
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
            AppearanceView(app: app)
            Divider()
            if let entry = app.history.entries.first {
                HStack {
                    Text("Last text").font(.headline)
                    Text(entry.detail).font(.caption).monospacedDigit().foregroundStyle(.secondary)
                    Spacer()
                    Button(app.copiedID == entry.id ? "Copied" : "Copy") { app.copyPastText(entry.id) }
                }
                ScrollView {
                    Text(entry.shown).font(.title3).lineSpacing(4).textSelection(.enabled)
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
