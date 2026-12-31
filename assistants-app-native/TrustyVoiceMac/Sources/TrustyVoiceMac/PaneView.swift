import SwiftUI
import VoiceMacCore

/// Why: a circle has no room for sentences and lists.
/// What: what the round face cannot say: notices, a kept text while Full is open, the shortcut editor, the engine and past texts. The
/// background is plain, because this is text; the buttons are glass.
/// Test: by hand on a Mac; its state is tested in `DictationControllerTests` and `ViewModeTests`.
struct PaneView: View {
    let app: DictationController
    let openRecording: @MainActor () -> Void
    let openSettings: @MainActor (SystemPermissions.Page) -> Void

    var body: some View {
        GlassEffectContainer {
            VStack(alignment: .leading, spacing: 10) {
                SessionNotes(app: app, openSettings: openSettings, textHeight: 96, isNotice: true)
                if showsEngine, app.draft == nil {
                    EngineView(app: app)
                    Button("Open a recording…", action: openRecording)
                }
                if app.isListInPane { HistoryView(app: app, height: 220).buttonStyle(.bordered) }
                // The notice of a newer build has its own button.
                if app.phase == .idle || app.phase == .recording || app.heldPlace == .mini, app.draft == nil,
                   !app.showsUpdateNotice || app.isPaneOpen || app.isHistoryOpen {
                    HStack {
                        Spacer()
                        Button("Close") { app.closePane() }
                    }
                }
            }
        }
        .buttonStyle(.glass)
        .padding(14)
        .frame(width: 380, alignment: .leading)
        .background(Color(nsColor: .windowBackgroundColor), in: .rect(cornerRadius: 16))
        .overlay {
            let edge = RoundedRectangle(cornerRadius: 16)
            if app.needsHeldNotice { edge.strokeBorder(.orange, lineWidth: 2) } else { edge.strokeBorder(.separator) }
        }
        .fixedSize()
        // This window is hardly ever the active one, so each click on it is a first click.
        .allowsWindowActivationEvents()
    }

    /// These notices send the user to the engine.
    private var showsEngine: Bool {
        switch app.phase {
        case .notice(.notReady), .notice(.recognitionFailed), .notice(.languageUnsupported): true
        default: app.isEngineInPane
        }
    }
}

/// Why: Mini and Full say the same about a dictation.
/// What: one plain line for the state with the buttons that help, or the shortcut editor. Nothing while all is well.
/// Test: by hand on a Mac.
struct SessionNotes: View {
    let app: DictationController
    let openSettings: @MainActor (SystemPermissions.Page) -> Void
    /// Of a kept text, which scrolls. Full makes it lower when it needs the room.
    var textHeight: CGFloat = 64
    /// Over another app and not in Full: there the user has to be told more, and can insert the text.
    var isNotice = false

    var body: some View {
        content
        if app.draft != nil { ShortcutEditor(app: app) } else { notes }
    }

    @ViewBuilder private var content: some View {
        switch app.phase {
        case .idle: if app.showsUpdateNotice, let build = app.updateNotice { updateNotice(build) }
        case .starting, .recording, .transcribing, .inserting: EmptyView()
        case .preparing:
            HStack {
                ProgressView().controlSize(.small)
                line("Wait, do not speak yet. The microphone is off.")
                Spacer()
                Button("Cancel") { app.cancel() }
            }
        case .notice(let notice):
            line(notice.line(shortcut: app.shortcut.spoken))
            HStack {
                if notice == .microphoneMissing {
                    Button("Open Microphone Settings") { openSettings(.microphone) }
                }
                Spacer()
                Button("Close") { app.dismiss() }
            }
        // Beside Mini, which shows the text itself.
        case .held where isNotice && !app.needsHeldNotice: EmptyView()
        case .held(_, let reason):
            if isNotice {
                Label { Text(reason.title) } icon: { Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.orange) }
                    .font(.headline)
                    .accessibilityAddTraits(.isHeader)
            }
            line(reason.line)
            if reason == .noField, let missing = app.missingField { line(missing.line).foregroundStyle(.secondary) }
            if isNotice, app.canInsertHeldText { line("To insert it now: click your text field, then Insert here.") }
            if let text = app.heldTextShown {
                ScrollView { Text(text).textSelection(.disabled).frame(maxWidth: .infinity, alignment: .leading) }
                    .frame(height: textHeight)
            } else {
                line("The text is not shown, because a password field is or may have been near.").foregroundStyle(.secondary)
            }
            HStack {
                if isNotice, app.canInsertHeldText { Button("Insert") { app.insertHeldText() } }
                Button("Copy") { app.copyHeldTextAndTell() }
                Button("Discard") { app.dismiss() }
                // In the row of the buttons, so that nothing moves below the pointer.
                if let copy = app.heldCopy { line(copy.line) }
            }
            if let blocked = isNotice ? app.blockedLine : app.isBlockedByHeldText ? "Copy or discard this text first." : nil {
                line(blocked).foregroundStyle(.orange)
            }
            if app.isHeldTextSaved {
                line("Or press \(app.shortcut.spoken) to speak again. This text stays in Past Transcriptions.").foregroundStyle(.secondary)
            }
            if app.hasEarlierText {
                line("An earlier text was not inserted either. It is in Past Transcriptions; the buttons here do not concern it.")
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder private func updateNotice(_ build: ReadyBuild) -> some View {
        Text(build.title).font(.headline).accessibilityAddTraits(.isHeader)
        line(ReadyBuild.restartLine)
        HStack {
            Button("Show Where") { app.showUpdatePlace() }
            Spacer()
            Button("Put Away") { app.putUpdateNoticeAway() }
        }
    }

    @ViewBuilder private var notes: some View {
        if app.isShortcutRefused {
            line("macOS refused \(app.shortcut.spoken): another app holds it.").foregroundStyle(.orange)
            Button("Use \(app.suggestion.spoken)") { app.useSuggestion() }
        } else if app.showsClashNote {
            line(app.shortcut.clashNote)
            HStack {
                Button("Use \(app.suggestion.spoken)") { app.useSuggestion() }
                Button("Keep \(app.shortcut.spoken)") { app.keepShortcut() }
            }
        }
        if app.isAccessibilityMissing {
            line("Accessibility is off, so text cannot be inserted. You can still copy it.").foregroundStyle(.orange)
            Button("Open Accessibility Settings") { openSettings(.accessibility) }
        }
    }

    private func line(_ text: String) -> some View {
        Text(text).font(.callout).fixedSize(horizontal: false, vertical: true)
    }
}

/// The shortcut itself, as a button that opens the editor.
struct ShortcutButton: View {
    let app: DictationController

    var body: some View {
        Button { app.editShortcut() } label: {
            Text(app.shortcut.symbols).font(.system(.body, design: .rounded).weight(.semibold))
        }
        .disabled(!app.canEditShortcut)
        .help("Change the shortcut")
        .accessibilityLabel("Shortcut \(app.shortcut.spoken). Change it.")
    }
}

private struct ShortcutEditor: View {
    let app: DictationController

    var body: some View {
        if let draft = app.draft {
            Divider()
            Text("Choose the modifiers and press a key. Your text field gets nothing now.").font(.callout)
            HStack(spacing: 6) {
                ForEach(Shortcut.Modifiers.all, id: \.name) { modifier, symbol, name in
                    Toggle("\(symbol) \(name)", isOn: Binding(
                        get: { draft.modifiers.contains(modifier) }, set: { _ in app.toggleDraftModifier(modifier) }))
                        .toggleStyle(.button)
                        .controlSize(.small)
                }
                Text(draft.keyLabel).font(.body.weight(.semibold)).frame(minWidth: 28)
                    .padding(.vertical, 2)
                    .overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(.tint))
                    .accessibilityLabel("Key \(draft.keyLabel)")
            }
            if let problem = app.draftProblem {
                Text(problem).font(.callout).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Button("Use \(draft.symbols)") { app.saveDraft() }.disabled(draft.problem != nil)
                Button("Keep \(app.shortcut.symbols)") { app.cancelDraft() }
            }
        }
    }
}
