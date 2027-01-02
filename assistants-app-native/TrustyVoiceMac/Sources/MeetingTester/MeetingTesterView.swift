import AppKit
import FileTranscript
import SwiftUI

/// Why: the meeting tester is used from start to end in one place, the Beta section of Full.
/// What: the choice of the app, the notice before Start, the running recording, the recordings, and the text of one.
/// Test: by hand on a Mac; its rules in `MeetingTesterModelTests`.
public struct MeetingTesterView: View {
    @Bindable private var model: MeetingTesterModel

    private let voices: MeetingVoices

    public init(model: MeetingTesterModel, voices: MeetingVoices) {
        self.model = model
        self.voices = voices
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let people = voices.list, model.phase == .idle {
                RememberedVoicesView(voices: voices, people: people)
            } else if model.isTextShown, model.phase == .idle {
                text
            } else {
                record
                if let message = model.message { line(message.line).foregroundStyle(.orange) }
                if !model.needsRoom { recordings }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        // Leaving the view takes a question away; a running recording goes on.
        .onDisappear {
            model.cancel()
            voices.hideList()
            voices.question = nil
        }
        .asksBeforeAVoiceIsStored(voices)
        .confirmationDialog("Delete this recording?", isPresented: Binding(get: { model.toDelete != nil },
                                                                           set: { if !$0 { model.toDelete = nil } }),
                            presenting: model.toDelete) { meeting in
            Button("Delete", role: .destructive) { Task { await model.delete(meeting) } }
            Button("Keep", role: .cancel) {}
        } message: { meeting in
            Text("The sound of \(name(meeting)) and its text are removed from this Mac. This cannot be undone.")
        }
    }

    @ViewBuilder private var record: some View {
        switch model.phase {
        case .idle:
            line("Records a meeting on this Mac, and writes the text after you stop. Both are saved on this Mac only.")
            HStack {
                Button("Record a Meeting…") {
                    voices.hideList()
                    model.choose()
                }
                if voices.hasVoices { Button("Remembered Voices…") { voices.showList() } }
            }
            // The user can go back while a voice is still being remembered; what came of it is said here too.
            if let message = voices.textLines.message { line(message).foregroundStyle(.secondary) }
        case .choosing(let apps):
            line("Which app is the meeting in? Apps that use the microphone now are listed.")
            ForEach(apps) { app in Button(app.name) { model.pick(app) } }
            if apps.isEmpty { line("No app uses the microphone at the moment. Join the meeting first.") }
            line(MeetingTesterModel.notOffered).foregroundStyle(.secondary)
            Button("In Person (this microphone only)") { model.pick(.inPerson) }
            Button("Cancel") { model.cancel() }
        case .confirming(let app):
            line(app.isInPerson ? "A meeting in person" : "A meeting in \(app.name)").font(.headline)
            line(MeetingTesterModel.notice).fontWeight(.semibold)
            if app.isBrowser { line(MeetingTesterModel.browserNote) }
            line(app.isInPerson
                ? "Your microphone is recorded, and the speakers are told apart afterwards."
                : "Your microphone is \u{201C}You\u{201D}; the sound of the app is the others. Use headphones: through "
                    + "loudspeakers your microphone hears the others, and their words appear as yours.")
            line("The sound and its text are saved on this Mac until you delete them here. Nothing is sent anywhere. Closing this window "
                 + "or changing to Mini ends the recording; so do sleep, a locked screen and quitting. It goes on while "
                 + "the window is covered, in the Dock or on another desktop.")
            HStack {
                Button("Start") { model.confirm() }.keyboardShortcut(.defaultAction)
                Button("Cancel") { model.cancel() }
            }
        case .starting: ProgressView("Starting")
        case .recording(let app):
            Label("Recording \(app.isInPerson ? "in person" : app.name)", systemImage: "record.circle.fill")
                .foregroundStyle(.red).font(.headline)
            Text(clock(model.seconds)).font(.largeTitle).monospacedDigit()
            ForEach(model.warnings, id: \.self) { line($0.line).foregroundStyle(.orange) }
            Button("Stop") { model.stop() }
            // Below Stop, so that a small window cuts the preview and never Stop.
            if model.isPreviewShown {
                Divider()
                MeetingPreviewView(preview: model.preview)
            }
        case .stopping: ProgressView("Closing the recording")
        }
    }

    @ViewBuilder private var recordings: some View {
        Divider()
        HStack {
            line("Recordings are in \(model.folder.path(percentEncoded: false))").foregroundStyle(.secondary).textSelection(.enabled)
            Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([model.folder]) }
                .disabled(model.meetings.isEmpty)
        }
        if model.isMakingText {
            line("A text is being made. The other texts can be opened or made when it is ready, or when you cancel it under Show Text.")
                .foregroundStyle(.secondary)
        }
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 10) {
                ForEach(model.meetings) { row($0) }
            }
        }
    }

    private func row(_ meeting: SavedMeeting) -> some View {
        HStack {
            VStack(alignment: .leading) {
                Text(name(meeting))
                Text(clock(meeting.seconds)).font(.callout).foregroundStyle(.secondary).monospacedDigit()
                if let end = meeting.end?.line { line(end).font(.callout).foregroundStyle(.secondary) }
                if model.textNotStarted.contains(meeting.id) {
                    line("It has no text yet, because another text was being made.").font(.callout).foregroundStyle(.orange)
                }
            }
            Spacer()
            if model.playing == meeting.id {
                Button("Stop Playing") { model.stopPlaying() }
            } else {
                Button("Play") { model.play(meeting) }
            }
            if model.textOf == meeting.id || model.withText.contains(meeting.id) {
                Button("Show Text") { model.showText(meeting) }.disabled(model.isMakingText(ofAnotherThan: meeting))
            } else {
                Button("Make Text") { model.makeText(meeting) }.disabled(model.isMakingText(ofAnotherThan: meeting))
            }
            Button("Delete…", role: .destructive) { model.toDelete = meeting }
        }
    }

    @ViewBuilder private var text: some View {
        HStack {
            Button("Back to the Recordings") { model.isTextShown = false }
            if case .done = model.text.state, let meeting = model.meetings.first(where: { $0.id == model.textOf }),
               !meeting.tracks.isEmpty {
                Button("Make Text Again") { model.makeText(meeting) }
            }
        }
        if case .done = model.text.state {
            line(model.isTextSaved ? "The text is saved beside the recording and is deleted with it. "
                + "So are the names that you give the speakers."
                : "This text, as it is here, is not saved. Copy what you want to keep.").foregroundStyle(.secondary)
        }
        if let message = model.message { line(message.line).foregroundStyle(.orange) }
        aboveTheText
        FileTranscriptView(model: model.text, title: model.meetings.first { $0.id == model.textOf }.map { name($0) },
                           below: { AnyView(SpeakerVoiceRow(voices: voices, turn: $0)) }, choose: nil)
            .onChange(of: voices.dueText, initial: true) { _, due in
                // A task of its own: a change of the view must not cancel the comparing.
                if due != nil { Task { await voices.compareIfDue() } }
            }
    }

    /// The message stands here also without a stored voice; `textLines` decides.
    @ViewBuilder private var aboveTheText: some View {
        let shown = voices.textLines
        if shown.offersList || voices.isBusy {
            HStack {
                if shown.offersList { Button("Remembered Voices…") { voices.showList() } }
                if voices.isBusy { ProgressView().controlSize(.small) }
            }
        }
        if let message = shown.message { line(message).foregroundStyle(.secondary) }
    }

    private func name(_ meeting: SavedMeeting) -> String {
        "\(meeting.inPerson ? "In person" : meeting.app), \(meeting.date.formatted(date: .abbreviated, time: .shortened))"
    }

    private func clock(_ seconds: Double) -> String {
        Duration.seconds(seconds.rounded(.down)).formatted(.time(pattern: .hourMinuteSecond))
    }

    private func line(_ text: String) -> some View {
        Text(text).fixedSize(horizontal: false, vertical: true)
    }
}
