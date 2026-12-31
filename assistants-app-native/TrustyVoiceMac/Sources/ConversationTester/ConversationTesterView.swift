import SwiftUI
import TrustyVoiceKit

/// Why: the user hears and sees what a spoken conversation with the Mac is like.
/// What: Start or Stop, what happens now, the texts with a copy button, and a field for typed text. While the microphone is
/// open, the state is red, as everywhere in the app.
/// Test: by hand on a Mac; its state in `ConversationTesterModelTests`.
public struct ConversationTesterView: View {
    @Bindable private var model: ConversationTesterModel
    @State private var typed = ""

    public init(model: ConversationTesterModel) { self.model = model }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Speak and pause, or type. The Mac reads your own words back. Your voice and the texts stay on this Mac. The sound is not saved, and the texts are gone when you press Start again or quit.")
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            controls
            if let note = model.note { Text(note).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true) }
            if model.canTryAgain {
                Button("Try Again") { model.tryAgain() }
                    .help("Reads the last text once more. The text itself is not added or sent again.")
            }
            if model.needsEchoChoice { choice }
            texts
            entry
        }
        .task { await model.lookForVoice() }
    }

    private var controls: some View {
        HStack(spacing: 12) {
            Button(model.isRunning ? "Stop" : "Start", systemImage: model.isRunning ? "stop.fill" : "mic.fill") {
                if model.isRunning { model.stop() } else { model.start() }
            }
            .buttonStyle(.borderedProminent)
            .tint(model.isRunning ? Color.red : Color.accentColor)
            .disabled(model.phase == .stopping)
            if model.isReading { Button("Stop Reading") { model.interrupt() } }
            Label(model.phase.name, systemImage: model.phase == .reading ? "speaker.wave.2.fill" : model.isRunning ? "record.circle.fill" : "mic.slash")
                .foregroundStyle(model.isRunning ? Color.red : Color.secondary)
                .accessibilityAddTraits(.updatesFrequently)
            Spacer()
            VStack(alignment: .trailing, spacing: 4) {
                Toggle("Small sounds, such as “hmm” and “right”", isOn: $model.hasSounds)
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .disabled(!model.hasSoundsForLanguage)
                Text(voiceLine).font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private var voiceLine: String {
        if !model.hasSoundsForLanguage { return "The small sounds are in English only." }
        guard let voice = model.voice else { return model.hasLookedForVoice ? "This Mac has no Apple voice for the language." : "" }
        let line = "Heard only, never written. Voice: \(voice.name)."
        return voice.quality == .standard ? line + " Better voices: System Settings, Accessibility, Spoken Content." : line
    }

    private var choice: some View {
        HStack(spacing: 12) {
            Button("I Use Headphones") { model.start(.headphones) }
                .help("The app does not remove its own voice. Without headphones it would hear itself.")
            Button("Go On Without Interruption") { model.start(.noInterruption) }
                .help("The app does not listen while it reads. “Stop Reading” ends the reading.")
        }
        .disabled(model.isRunning)
    }

    private var texts: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(model.lines) { line in
                    HStack(alignment: .firstTextBaseline) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(line.text).font(.title3).textSelection(.enabled)
                            if line.isOwnVoice {
                                Text("Not read back: this may be the voice of the app itself.").font(.caption).foregroundStyle(.secondary)
                            } else if line.isTyped {
                                Text("Typed").font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                        Button(model.copiedID == line.id ? "Copied" : "Copy") { model.copy(line) }
                    }
                }
                if !model.heard.isEmpty { Text(model.heard).font(.title3).foregroundStyle(.secondary) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .defaultScrollAnchor(.bottom, for: .sizeChanges)
        .frame(maxHeight: .infinity)
    }

    private var entry: some View {
        HStack {
            TextField(model.canSend ? "Type a text and press Return" : "Press Start first, then type here", text: $typed)
                .textFieldStyle(.roundedBorder)
                .onSubmit(send)
            Button("Send", action: send).disabled(!model.canSend || typed.isEmpty)
        }
        .disabled(!model.canSend)
    }

    private func send() { if model.send(typed) { typed = "" } }
}
