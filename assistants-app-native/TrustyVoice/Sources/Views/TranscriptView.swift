import SwiftUI

/// The transcript of one recording: why there is none, the start, the progress, or the text.
struct TranscriptView: View {
    let recording: Recording
    let model: TranscriptModel
    let isRecording: Bool
    @Environment(\.scenePhase) private var phase

    var body: some View {
        List {
            Section { status } footer: {
                Text("The transcript is made and stored on this device only. It is not in the backup, and it is deleted with the recording.")
            }
            if case .made(let transcript) = model.saved[recording.id] { TranscriptText(transcript: transcript) }
        }
        .navigationTitle("Transcript")
        .navigationBarTitleDisplayMode(.inline)
        .task { model.load(recording) }
        // The user may have changed something in Settings.
        .task(id: phase) { if phase == .active { await model.checkAvailability() } }
    }

    @ViewBuilder private var status: some View {
        Text(recording.date, format: .dateTime.day().month().year().hour().minute()).font(.headline)
        if model.saved[recording.id] == .unreadable { Text("The stored transcript could not be read. You can make it again.") }
        if let run = model.run {
            if run.id == recording.id {
                TranscriptProgress(run: run)
                Button("Cancel", role: .cancel, action: model.cancel).disabled(run.isCancelling)
            } else {
                Text("Another transcript is being made. Wait for it to end.")
            }
        } else {
            switch model.availability {
            case nil: ProgressView("Checking")
            case .ready?: start
            case .unavailable(let reason)?: Label(reason, systemImage: "info.circle")
            case .downloading?: Text("iOS is downloading Apple's speech files for this language. Open this screen again later.")
            case .needsDownload?: download
            }
        }
    }

    @ViewBuilder private var start: some View {
        if !model.canNameSpeakers {
            Text("This version cannot tell speakers apart. A new transcript has no speaker labels.").font(.footnote)
        }
        if isRecording { Text("Stop the recording first.").font(.footnote) }
        if model.canNameSpeakers, case .made(let transcript) = model.saved[recording.id], transcript.unlabelledWords != nil {
            Button("Add the speaker labels", systemImage: "person.2") { model.addSpeakers(to: recording) }
                .disabled(isRecording || !model.isReady)
        }
        Button(hasTranscript ? "Make the transcript again" : "Make a transcript", systemImage: "text.quote") { model.start(recording) }
            .disabled(isRecording || !model.isReady)
    }

    @ViewBuilder private var download: some View {
        Text(AppleDownload.text)
        if model.isDownloading {
            ProgressView("Downloading")
        } else {
            Button("Download Apple's speech files", systemImage: "arrow.down.circle") { Task { await model.download() } }
        }
    }

    private var hasTranscript: Bool {
        if case .made = model.saved[recording.id] { true } else { false }
    }
}

/// Nothing is downloaded before a tap.
/// Test: `theDownloadSaysWhatItNeeds`
enum AppleDownload {
    static let text = "Apple's speech files for this language are not on this device, so no transcript can be made. "
        + "iOS can download them from Apple. This needs a network connection, and Apple sets the size of the download. "
        + "iOS may remove the files later; then this screen asks for the download again. No sound is sent."
}

private struct TranscriptProgress: View {
    let run: TranscriptModel.Run

    var body: some View {
        VStack(alignment: .leading) {
            switch run.step {
            case _ where run.isCancelling: ProgressView("Cancelling")
            case .joining(let part): ProgressView("Reading the recording", value: part)
            case .words(let part): ProgressView("Writing the text", value: part)
            case .speakers(let part): ProgressView("Telling the speakers apart", value: part)
            }
            Text("Keep the app open.").font(.footnote)
        }
    }
}

private struct TranscriptText: View {
    let transcript: Transcript

    var body: some View {
        Section {
            if let note = transcript.labelNote { Text(note).font(.footnote) }
            ForEach(transcript.gaps, id: \.start) { gap in
                Label(gap.text, systemImage: "exclamationmark.triangle").font(.footnote)
            }
            if transcript.lines.isEmpty { Text("No speech was found.") }
            ForEach(Array(transcript.lines.enumerated()), id: \.offset) { _, line in
                VStack(alignment: .leading) {
                    Text(line.heading(hasSpeakers: transcript.hasSpeakers)).font(.footnote).foregroundStyle(.secondary)
                    Text(line.text).textSelection(.enabled)
                }
                .accessibilityElement(children: .combine)
            }
        }
    }
}

/// Test: `anAppThatEndsWhileTheSpeakersAreToldApartKeepsTheWords`
extension Transcript {
    /// Why no line has a speaker. Nil when something looked for them.
    var labelNote: String? {
        if hasSpeakers { return nil }
        return unlabelledWords == nil ? "This transcript has no speaker labels." : "The text is complete, but its speaker labels are missing."
    }
}

/// Test: `theHeadingNeverInventsASpeaker`
extension Transcript.Line {
    func heading(hasSpeakers: Bool) -> String {
        guard hasSpeakers else { return timeText(start) }
        return "\(speaker.map { "Speaker \($0)" } ?? "Speaker not known"), \(timeText(start))"
    }
}

extension AudioGap {
    var text: String {
        if let end { return "The sound from \(timeText(start)) to \(timeText(end)) is missing or damaged." }
        return "The sound after \(timeText(start)) is missing or damaged."
    }
}
