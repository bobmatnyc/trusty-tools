import AppKit
import SwiftUI

/// Why: the user reads who said what in a recording that they opened.
/// What: the progress, one plain line about a problem, or the turns. Each turn has its label in words beside the
/// colour; a click on it opens a field for a name. All below the title scrolls, so a low window cuts nothing.
/// The colours are for text on the background of this window, in light and in dark mode.
/// Test: by hand on a Mac; its state in `FileTranscriptModelTests`.
public struct FileTranscriptView: View {
    /// The title, the line below it and a little more. The padding is not in it.
    nonisolated public static let minHeight: CGFloat = 60

    private let model: FileTranscriptModel
    private let title: String?
    private let choose: (@MainActor () -> Void)?
    /// What stands below the first turn of each speaker.
    private let below: (@MainActor (SpokenTurn) -> AnyView)?
    private enum Focus: Hashable { case name, label(Int) }
    @FocusState private var focus: Focus?

    /// A recorded meeting gives a `title` and no `choose`: there is no file to open here, and the view around it has the padding.
    public init(model: FileTranscriptModel, title: String? = nil, below: (@MainActor (SpokenTurn) -> AnyView)? = nil,
                choose: (@MainActor () -> Void)?) {
        self.below = below
        self.model = model
        self.title = title
        self.choose = choose
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if model.hasClearedNames {
                        line("The names were cleared, because the speakers were told apart anew. Click a label to name a speaker.")
                            .foregroundStyle(.orange)
                    }
                    content
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(minWidth: 448, maxWidth: .infinity, minHeight: Self.minHeight, maxHeight: .infinity, alignment: .topLeading)
        .padding(choose == nil ? 0 : 16)
        .background(Color(nsColor: .textBackgroundColor))
    }

    private var header: some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(title ?? model.file?.lastPathComponent ?? "No recording").font(.headline).lineLimit(1).truncationMode(.middle)
                if case .done(let transcript) = model.state, !transcript.turns.isEmpty {
                    Text("Labelled after the recording").foregroundStyle(.secondary)
                }
            }
            Spacer()
            if case .done(let transcript) = model.state, !transcript.turns.isEmpty {
                Button(model.copied == .all ? "Copied" : "Copy All") { model.copyAll() }
                    .accessibilityLabel(model.copied == .all ? "Copied the whole transcript" : "Copy the whole transcript")
            }
            if let choose { Button("Open a recording…", action: choose) }
        }
    }

    @ViewBuilder private var content: some View {
        switch model.state {
        case .empty:
            line("Open a sound file from this Mac. Trusty Voice records nothing here, and nothing leaves this Mac.")
        case .cancelled:
            line(choose == nil ? "Cancelled. The recording is kept." : "Cancelled. The temporary copy is deleted.")
            if model.file != nil { Button("Start Again") { model.again() } }
        case .working(let step):
            progress(step)
            Button("Cancel") { model.cancel() }
        case .needsAppleFiles:
            line("Apple's speech files for your language are not on this Mac. macOS downloads them from Apple and does "
                 + "not tell the size. Your recording stays on this Mac.")
            HStack {
                Button("Download") { model.download() }
                Button("Cancel") { model.cancel() }
            }
        case .downloading:
            ProgressView("Downloading Apple's speech files")
            Button("Cancel") { model.cancel() }
        case .failed(let problem):
            line(problem.line)
            Button("Try Again") { model.again() }
        case .done(let transcript):
            turns(transcript)
        }
    }

    @ViewBuilder private func progress(_ step: FileStep) -> some View {
        switch step {
        case .reading(let part): ProgressView("Reading the file", value: part)
        case .waiting:
            ProgressView("Waiting for your dictation, which goes first. The text step starts again afterwards.")
        case .words(let part): ProgressView("Writing the text", value: part)
        case .speakers(let part):
            // The last part, joining the voices, reports nothing.
            if part < 1 {
                ProgressView("Telling the speakers apart", value: part)
            } else {
                ProgressView("Telling the speakers apart, last part")
            }
        }
    }

    @ViewBuilder private func turns(_ transcript: FileTranscript) -> some View {
        if let earlyEnd = transcript.earlyEnd { line(earlyEnd).foregroundStyle(.orange) }
        if let note = transcript.speakerNote { line(note).foregroundStyle(.orange) }
        ForEach(transcript.repeatedLabels, id: \.self) { label in
            line("More than one speaker is called \u{201C}\(label)\u{201D}. They are still different speakers, each with an own colour.")
        }
        LazyVStack(alignment: .leading, spacing: 14) {
            let firsts = transcript.firstTurns
            ForEach(transcript.turns) { row($0, isFirst: firsts.contains($0.id)) }
        }
    }

    private func row(_ turn: SpokenTurn, isFirst: Bool) -> some View {
        let color = Color(SpeakerColor.of(turn.speaker))
        let isCopied = model.copied == .turn(turn.id)
        return HStack(alignment: .top, spacing: 10) {
            RoundedRectangle(cornerRadius: 2).fill(color).frame(width: 4).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 8) {
                    Text(turn.time).monospacedDigit().foregroundStyle(.secondary)
                    label(turn, color)
                    if turn.isOverlap {
                        Text("overlap").padding(.horizontal, 5)
                            .overlay(RoundedRectangle(cornerRadius: 4).strokeBorder(.secondary))
                            .help("Two people speak at once in this part")
                    }
                }
                .font(.callout)
                Text(turn.text).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if isFirst, let below { below(turn) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Button(isCopied ? "Copied" : "Copy") { model.copy(turn) }
                .controlSize(.small)
                .accessibilityLabel("\(isCopied ? "Copied" : "Copy") \(turn.label), \(turn.time)")
        }
        .fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private func label(_ turn: SpokenTurn, _ color: Color) -> some View {
        if model.namingTurn == turn.id {
            TextField(turn.numberedLabel, text: Binding(get: { model.typedName }, set: { model.typedName = $0 }))
                .textFieldStyle(.roundedBorder)
                .frame(width: 220)
                .autocorrectionDisabled()
                .focused($focus, equals: .name)
                .onSubmit {
                    model.saveName()
                    focus = .label(turn.id)
                }
                .onExitCommand {
                    model.cancelNaming()
                    focus = .label(turn.id)
                }
                .task { focus = .name }
                .help("Return keeps the name. Esc changes nothing.")
                .accessibilityLabel("Name for \(turn.numberedLabel)")
        } else if turn.speaker != nil {
            Button { model.startNaming(turn) } label: {
                Text(turn.label).fontWeight(.semibold).foregroundStyle(color)
            }
            .buttonStyle(.plain)
            .focused($focus, equals: .label(turn.id))
            .help("Click to name this speaker")
            .accessibilityLabel(turn.name == nil ? turn.label : "\(turn.label), your name for \(turn.numberedLabel)")
            .accessibilityHint("Opens a field for the name of this speaker")
        } else {
            Text(turn.label).fontWeight(.semibold).foregroundStyle(color)
        }
    }

    private func line(_ text: String) -> some View {
        Text(text).fixedSize(horizontal: false, vertical: true)
    }
}

extension Color {
    fileprivate init(_ speaker: SpeakerColor?) {
        guard let speaker else {
            self = .secondary
            return
        }
        self.init(nsColor: NSColor(name: nil) { appearance in
            let isDark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            let value = isDark ? speaker.dark : speaker.light
            func part(_ shift: UInt32) -> CGFloat { CGFloat((value >> shift) & 0xFF) / 255 }
            return NSColor(srgbRed: part(16), green: part(8), blue: part(0), alpha: 1)
        })
    }
}
