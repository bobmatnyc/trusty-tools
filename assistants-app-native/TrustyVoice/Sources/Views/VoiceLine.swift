import AVFAudio
import SwiftUI
import TrustyVoiceKit

/// Why: the user can only get a better voice if the app says which one speaks and where iOS has others.
/// What: the name of the voice in use. It looks again when voices come or go and when the app returns.
/// Test: `VoiceLineTests`
struct VoiceLine: View {
    let usesMarin: Bool
    @State private var text: String?
    @Environment(\.scenePhase) private var phase

    var body: some View {
        // The stack is there without a text too, so that the work below runs.
        VStack(alignment: .leading) {
            if usesMarin {
                Label(Self.marinText, systemImage: "waveform").font(.footnote)
            } else if let text { Label(text, systemImage: "waveform").font(.footnote) }
        }
        .task(id: phase) { await look() }
        .onReceive(NotificationCenter.default.publisher(for: AVSpeechSynthesizer.availableVoicesDidChangeNotification)) { _ in
            Task { await look() }
        }
    }

    static let marinText = "Voice: Marin, an AI voice. Your Mac sends the text of the answers to OpenAI. If Marin cannot speak, a message says why."

    /// Off the main actor: the system can take a moment to list its voices.
    private func look() async {
        text = await Task.detached { Self.text(for: .inUse(for: SpeechLanguage.current())) }.value
    }

    nonisolated static func text(for voice: AppleVoice?) -> String {
        guard let voice else { return "No suitable Apple voice for your language and region is installed, so answers are shown as text only." }
        guard voice.quality == .standard else { return "Voice: \(voice.name), an Apple voice." }
        // Another region may have a better one installed already, so the hint names the region of this voice.
        let region = SpeechLanguage.name(of: Locale(identifier: voice.language))
        return "Voice: \(voice.name), an Apple voice. Better voices for \(region) may be available in iOS Settings > Accessibility > \(settingsPage) > Voices."
    }

    /// Apple's iPhone User Guide, "Hear what's on the screen or typed": the page has a new name since iOS 26.
    private nonisolated static var settingsPage: String {
        if #available(iOS 26, *) { "Read & Speak" } else { "Spoken Content" }
    }
}
