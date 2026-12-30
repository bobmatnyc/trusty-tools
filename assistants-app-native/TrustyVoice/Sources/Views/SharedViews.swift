import SwiftUI

/// Always on the screen: whether the microphone is open, the speech language and the audio devices in use.
struct MicrophoneBar: View {
    let state: MicrophoneState
    let isWaiting: Bool
    let route: AudioRoute
    let language: String

    private var title: String {
        isWaiting ? "\(state.title), waiting for “\(ConversationModel.wakePhrase.title)”" : state.title
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Label(title, systemImage: isWaiting ? "ear" : state.symbol)
                .font(.headline)
                .foregroundStyle(state == .closed ? Color.primary : Color.red)
            Text("Language: \(language). \(route.current)").font(.footnote)
            if route.hasChanged {
                Label("The audio device changed while listening.", systemImage: "arrow.triangle.swap").font(.footnote)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal)
        .padding(.vertical, 8)
        .background(.bar)
        .accessibilityElement(children: .combine)
        .onChange(of: title) { _, title in
            AccessibilityNotification.Announcement(title).post()
        }
    }
}

extension MicrophoneState {
    var title: String {
        switch self {
        case .closed: "Microphone off"
        case .opening: "Microphone starting"
        case .open: "Microphone on"
        case .paused: "Microphone paused"
        case .closing: "Microphone stopping"
        case .uncertain: "Microphone may still be on"
        }
    }

    var symbol: String {
        switch self {
        case .closed: "mic.slash"
        case .opening, .closing: "ellipsis.circle"
        case .open: "mic.fill"
        case .paused: "pause.circle"
        case .uncertain: "exclamationmark.triangle"
        }
    }
}

/// Start or Stop, whichever applies.
struct MicrophoneButton: View {
    let state: MicrophoneState
    let startTitle: String
    let start: @MainActor () -> Void
    let stop: @MainActor () async -> Void

    var body: some View {
        Button {
            if state.isRunning { Task { await stop() } } else { start() }
        } label: {
            Label(state.isRunning ? "Stop" : startTitle, systemImage: state.isRunning ? "stop.fill" : "mic.fill")
                .frame(maxWidth: .infinity)
        }
        .buttonStyle(.borderedProminent)
        .controlSize(.large)
        .tint(state.isRunning ? .red : .accentColor)
        .disabled(state == .closing)
        .accessibilityHint(state.isRunning ? "Closes the microphone" : "Opens the microphone")
    }
}

/// Every message stays above the tabs until the user dismisses it or starts again. The newest is on top.
/// Many or long messages scroll in their own area, so that they never fill the screen.
struct NoticeArea: View {
    let notices: [Notice]
    let speakAgain: @MainActor (Notice) -> Void
    let dismiss: @MainActor (Notice) -> Void
    @Environment(\.verticalSizeClass) private var height
    @State private var contentHeight: CGFloat = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if notices.count > 1 { Text("\(notices.count) messages").font(.footnote) }
            if !notices.isEmpty {
                ScrollView {
                    VStack { NoticeList(notices: notices, speakAgain: speakAgain, dismiss: dismiss) }
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { contentHeight = $0 }
                }
                .frame(height: min(contentHeight, height == .compact ? 110 : 240))
            }
        }
        .padding(.horizontal)
        .onChange(of: notices) { old, new in
            // By `id`: a message that loses its button is not new.
            let added = new.filter { notice in !old.contains { $0.id == notice.id } }.map(\.text)
            guard !added.isEmpty else { return }
            // High, so that the state of the microphone, which changes at the same time, does not cut it off.
            var text = AttributedString(added.joined(separator: " "))
            text.accessibilitySpeechAnnouncementPriority = .high
            AccessibilityNotification.Announcement(text).post()
        }
    }
}

private struct NoticeList: View {
    let notices: [Notice]
    let speakAgain: @MainActor (Notice) -> Void
    let dismiss: @MainActor (Notice) -> Void
    @Environment(\.openURL) private var openURL

    var body: some View {
        ForEach(notices) { notice in
            VStack(alignment: .leading) {
                Label(notice.text, systemImage: "exclamationmark.triangle")
                HStack {
                    if notice.needsSettings, let settings = URL(string: UIApplication.openSettingsURLString) {
                        Button("Open Settings") { openURL(settings) }
                    }
                    if let again = notice.again { Button(again.title) { speakAgain(notice) } }
                    Button("Dismiss") { dismiss(notice) }
                        .accessibilityLabel("Dismiss: \(notice.text)")
                }
                .buttonStyle(.bordered)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
            .background(.yellow.opacity(0.2), in: .rect(cornerRadius: 12))
        }
    }
}
