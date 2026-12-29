import SwiftUI

/// Why: every license here asks that its notice goes with each copy, the app included.
/// What: the notices of the packages and the speaker models, read from unchanged copies of their own files. Only
/// `modelCredits` is written for this app: it has the credits that CC BY 4.0 asks for.
/// Test: `everyLicenseIsInTheApp`
enum License: String, CaseIterable, Identifiable {
    case trusty = "LICENSE", muesli = "LICENSE-muesli-ios"
    case fluidAudio = "FluidAudio-LICENSE.txt", fastcluster = "fastcluster-LICENSE.txt", vbx = "VBx-LICENSE.txt"
    case modelCredits = "SpeakerModels-CREDITS.txt", modelNotice = "SpeakerModels-NOTICE.txt"
    case modelLicense = "SpeakerModels-LICENSE.txt"
    var id: String { rawValue }

    var title: String {
        switch self {
        case .trusty: "Trusty Voice and TrustyVoiceKit"
        case .muesli: "Muesli for iOS: parts of the microphone capture derive from it (github.com/Muesli-HQ/muesli-ios)"
        case .fluidAudio: "FluidAudio: tells speakers apart (github.com/FluidInference/FluidAudio)"
        case .fastcluster: "fastcluster: part of FluidAudio (github.com/fastcluster/fastcluster)"
        case .vbx: "VBx: FluidAudio contains code that derives from it (github.com/BUTSpeechFIT/VBx)"
        case .modelCredits: "Speaker models: credits"
        case .modelNotice: "Speaker models: notice of Fluid Inference"
        case .modelLicense: "Speaker models: Creative Commons Attribution 4.0 International"
        }
    }

    /// Nil when the file is missing from the app, which is a build error that a test finds.
    var text: String? {
        Bundle.main.url(forResource: rawValue, withExtension: nil).flatMap { try? String(contentsOf: $0, encoding: .utf8) }
    }
}

struct LicensesView: View {
    let log: AudioLog
    static let privacyText = "Your speech is recognized on this device. The app has no account. It sends the text of a turn only if you paired it with your own Mac, and only to that Mac. If you turn on the Marin voice, your Mac sends the text of the answers to OpenAI, which makes the voice; your own voice stays on this device. The app saves sound only when you record a meeting, and that stays on this device until you delete it. A transcript is made only when you ask for it, on this device, and is deleted with its recording. The models that tell speakers apart are part of the app. iOS downloads speech files from Apple only after you tap Download."

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                Text(Self.privacyText)
                NavigationLink { AudioLogView(log: log) } label: { Label("Audio log", systemImage: "list.bullet.rectangle") }
                ForEach(License.allCases) { license in
                    Text(license.title).font(.headline).accessibilityAddTraits(.isHeader)
                    Text(license.text ?? "This license text is missing from the app.").font(.footnote)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding()
        }
        .navigationTitle("About and licenses")
        .navigationBarTitleDisplayMode(.inline)
    }
}
