import SwiftUI

/// The recordings, and the start of a new one. `MeetingBar` shows the running one.
struct MeetingView: View {
    @Bindable var model: MeetingModel
    let transcripts: TranscriptModel
    /// The recording whose transcript is on the screen.
    @State private var shown: Recording.ID?

    var body: some View {
        List {
            Section {
                ForEach(model.recordings) { recording in
                    RecordingRow(recording: recording, isPlaying: model.playing == recording.id,
                                 isTranscribing: transcripts.run?.id == recording.id,
                                 play: { model.play(recording) }, stop: model.stopPlaying,
                                 showTranscript: { shown = recording.id },
                                 delete: { model.toDelete = recording })
                }
                if model.recordings.isEmpty { Text("No recordings.") }
            } footer: {
                Text("Recordings and their transcripts stay on this device until you delete the recording. They are not in its backup.")
            }
        }
        .navigationDestination(item: $shown) { id in
            if let recording = model.recordings.first(where: { $0.id == id }) {
                TranscriptView(recording: recording, model: transcripts, isRecording: model.microphone.state.isRunning)
            }
        }
        .safeAreaInset(edge: .bottom) {
            if !model.microphone.state.isRunning {
                Button(action: model.start) {
                    Label("Record a meeting", systemImage: "record.circle").frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .disabled(!model.isReady || model.isRecovering)
                .accessibilityHint("Opens the microphone")
                .padding()
            }
        }
        .alert(MeetingNotice.title, isPresented: $model.showsNotice) {
            Button(MeetingNotice.confirm, action: model.confirmNotice)
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(MeetingNotice.text)
        }
        .confirmationDialog("Delete this recording?", isPresented: asksToDelete, titleVisibility: .visible,
                            presenting: model.toDelete) { recording in
            Button("Delete", role: .destructive) {
                transcripts.forget(recording)
                Task { await model.delete(recording) }
            }
        } message: { recording in
            Text("The recording of \(recording.date.formatted(date: .abbreviated, time: .shortened)) cannot be brought back. Its transcript is deleted too.")
        }
    }

    private var asksToDelete: Binding<Bool> {
        Binding(get: { model.toDelete != nil }, set: { if !$0 { model.toDelete = nil } })
    }
}

/// This wording is fixed; a test compares it. After a change of its meaning, rename the marker
/// in `MeetingStore`, so that every user confirms it again.
/// Test: `theMeetingNoticeIsTheApprovedOne`
enum MeetingNotice {
    static let title = "You are about to record other people"
    static let text = "Tell everyone that you are recording, and record only if they agree. "
        + "The audio stays on this device until you delete it."
    static let confirm = "I understand, record"
}

/// Above all tabs while a meeting is recorded: the state, the recorded time, and Stop.
struct MeetingBar: View {
    let model: MeetingModel

    var body: some View {
        if model.microphone.state.isRunning {
            ViewThatFits {
                HStack {
                    status
                    Spacer()
                    buttons
                }
                VStack(alignment: .leading) {
                    status
                    buttons
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
            .background(.red.opacity(model.phase == .recording ? 0.2 : 0.05))
            .onChange(of: model.phase) { _, phase in
                AccessibilityNotification.Announcement(phase.title).post()
            }
        }
    }

    private var status: some View {
        VStack(alignment: .leading) {
            Label(model.phase.title, systemImage: model.phase.symbol).font(.headline)
            Text("Recorded: \(timeText(model.seconds))").monospacedDigit()
        }
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder private var buttons: some View {
        if model.phase == .paused {
            Button("Resume") { Task { await model.resume() } }.buttonStyle(.bordered)
        }
        Button("Stop", systemImage: "stop.fill") { Task { await model.stop() } }
            .buttonStyle(.borderedProminent)
            .tint(.red)
            .disabled(model.phase == .stopping)
            .accessibilityLabel("Stop the recording")
    }
}

extension MeetingModel.Phase {
    /// Only `idle` and `paused` may say "Not recording": in every other phase sound may be on its way to the files.
    /// Test: `noStatusDeniesARecordingThatMayRun`
    var title: String {
        switch self {
        case .idle: "Not recording"
        case .starting: "Starting the recording"
        case .recording: "Recording the meeting"
        case .noSound: "Waiting for sound from the microphone"
        case .paused: "Paused. Not recording."
        case .stopping: "Saving the recording"
        }
    }

    var symbol: String {
        switch self {
        case .idle: "circle"
        case .starting, .stopping: "ellipsis.circle"
        case .recording: "record.circle.fill"
        case .noSound: "exclamationmark.triangle"
        case .paused: "pause.circle"
        }
    }
}

private struct RecordingRow: View {
    let recording: Recording
    let isPlaying: Bool
    let isTranscribing: Bool
    let play: @MainActor () -> Void
    let stop: @MainActor () -> Void
    let showTranscript: @MainActor () -> Void
    let delete: @MainActor () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading) {
                Text(recording.date, format: .dateTime.day().month().year().hour().minute()).font(.headline)
                Text("\(timeText(recording.seconds)), \(Int64(recording.bytes).formatted(.byteCount(style: .file)))").font(.footnote)
                if recording.isUnreadable { Text("This recording could not be read.").font(.footnote) }
                if isTranscribing { Text("A transcript is being made.").font(.footnote) }
                if recording.isUnfinished { Text("Not closed yet. The end may be missing.").font(.footnote) }
            }
            .accessibilityElement(children: .combine)
            ViewThatFits(in: .horizontal) {
                HStack { buttons }
                VStack(alignment: .leading) { buttons }
            }
            // Without a style of their own, a tap on the row would press both.
            .buttonStyle(.bordered)
        }
    }

    @ViewBuilder private var buttons: some View {
        Button(isPlaying ? "Stop playing" : "Play", systemImage: isPlaying ? "stop.fill" : "play.fill") {
            if isPlaying { stop() } else { play() }
        }
        .disabled(recording.chunks.isEmpty)
        Button("Transcript", systemImage: "text.quote", action: showTranscript).disabled(recording.chunks.isEmpty)
        Button("Delete", systemImage: "trash", role: .destructive, action: delete)
    }
}

/// Such as 1:02:03.
func timeText(_ seconds: Double) -> String {
    Duration.seconds(seconds.rounded(.down)).formatted(.time(pattern: .hourMinuteSecond))
}
