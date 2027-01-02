import FileTranscript
import MeetingTester
import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: some work needs room: a longer text to read, a sound file with its speakers, the lists of past texts and of own words.
/// What: six modes in a list at the left, and the page of the chosen one. Above them, in every mode, is the running
/// dictation: the wave from edge to edge, and below it the buttons and the words. The running version is below the list. Texts have a plain background.
/// Test: by hand on a Mac; its rules in `ViewModeTests`, `FullSectionTests` and `FullLayoutTests`, its frame in `FullPictureTests`.
struct FullView: View {
    let app: DictationController
    let file: FileTranscriptModel
    let beta: BetaTesters
    let menu: NSMenu
    let openRecording: @MainActor () -> Void
    let openSettings: @MainActor (SystemPermissions.Page) -> Void
    @State private var isVisible = true
    @Environment(\.colorScheme) private var scheme
    @Environment(\.colorSchemeContrast) private var contrast

    var body: some View {
        FullFrame(version: .running, section: app.section, choose: { app.choose($0) }) {
            Trace(app: app, isRound: false, isVisible: isVisible)
        } controls: {
            controls.buttonStyle(.glass)
        } messages: { height in
            messages(window: height).buttonStyle(.glass)
        } page: {
            page
        }
        .frame(minWidth: FullLayout.windowWidth, minHeight: FullLayout.windowHeight)
        .onWindowVisibility { isVisible = $0 }
        .toolbar {
            // Beside the window buttons, and the only item, so it never goes into an overflow.
            ToolbarItem(placement: .navigation) { MiniButton(isRecording: app.phase == .recording) { app.switchView(to: .mini) } }
            // It has its own ground.
            .sharedBackgroundVisibility(.hidden)
        }
    }

    /// As high as its content, up to a limit; then it scrolls. Without a message its height is 0.
    /// The notice before a meeting and Stop in it must be whole, so meanwhile a kept text is lower.
    private func messages(window: CGFloat) -> some View {
        let isMeetingFirst = app.section == .meeting && beta.meeting.needsRoom
        let limit = FullLayout.messagesLimit(window: window, isMeetingFirst: isMeetingFirst,
                                             hasMeetingMessage: beta.meeting.message != nil)
        return ScrollView {
            // The room around the messages is there only with one.
            Group(subviews: SessionNotes(app: app, openSettings: openSettings, textHeight: FullLayout.keptTextHeight(limit: limit))) { notes in
                if !notes.isEmpty {
                    VStack(alignment: .leading, spacing: 10) { ForEach(notes) { $0 } }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.vertical, 10)
                        .padding(.horizontal, FullLayout.edge)
                }
            }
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
                .foregroundStyle(app.isMicrophoneOpen ? Color(ModeColors.of(scheme, hasMoreContrast: contrast == .increased).live) : Color.primary)
            ShortcutButton(app: app)
            MenuButton(menu: menu)
        }
        .font(.callout.weight(.semibold))
    }

    @ViewBuilder private var page: some View {
        switch app.section {
        case .dictation: typing
        case .file: FileTranscriptView(model: file, choose: openRecording)
        case .history:
            VStack(alignment: .leading, spacing: 10) {
                // The name that the messages and the menu of the robot use.
                Text("Past Transcriptions").font(.headline).accessibilityAddTraits(.isHeader)
                HistoryView(app: app, height: nil)
            }
            .padding(16)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .background(Color(nsColor: .textBackgroundColor))
        case .words: WordsView(words: app.words)
        case .conversation: BetaView(testers: beta, shown: .conversation)
        case .meeting: BetaView(testers: beta, shown: .meeting)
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

/// The way to Mini: a small picture of it. It starts no recording.
private struct MiniButton: View {
    let isRecording: Bool
    let action: @MainActor () -> Void

    var body: some View {
        Button(action: action) {
            MiniMark(isRecording: isRecording)
                .frame(width: 54, height: 32)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        // While the user dictates into another app, Full is not the active window, and the first click must do it.
        .allowsWindowActivationEvents()
        .help("Switch to Mini")
        .accessibilityLabel("Switch to Mini")
        .accessibilityValue(isRecording ? "Recording" : "")
    }
}
